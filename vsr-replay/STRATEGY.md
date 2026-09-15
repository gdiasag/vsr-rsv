# Consuming Mocket's generated test cases in Rust

Mocket generates test cases from a TLA+ specification and then executes
them against a **Java** implementation. This crate keeps the first half and
replaces the second.

```
VR_INC_RESEND.tla            VR_STATE_TRANSFER.tla
      │  tlc -dump dot,colorize,actionlabels
      ▼
   state.dot ──────────────┐
      │  path_generator.py │  Mocket, unchanged
      ▼                    │
  .node + .edge ───────────┘
      │
      │  vsr-replay          ← this crate, replacing Mocket's Java testbed
      ▼
 vsr-view-change::Replica    vsr-state-transfer::Replica
```

Both specifications have a target. `tla.rs` and `graph.rs` are shared —
the same parser reads both specs' state labels without a special case —
while the parts that encode a spec, the action-recovery table and the
abstraction function, are kept as separate as the ports themselves, in
`view_change/` and `state_transfer/`.

## What Mocket is, and which half we use

**`inputs/path_generator.py`** (256 lines of Python) reads TLC's state
graph and walks it, **edge-coverage guided**: it forks a new path whenever a
node has more than one unvisited out-edge, and terminates a path when it
reaches the `END_ACTION` *or* when every out-edge from the current state has
already been covered. Optional partial-order reduction collapses diamond
structures. This half is language-agnostic and we use it as-is.

**The `Mocket/` Maven module** instruments an annotated Java SUT with a
javaagent, blocks each node at each `@MocketAction`, and releases them in
path order from a socket server, comparing the `@MocketVariable`-annotated
fields at each step. This half we discard, and not only because the target
language is wrong — see "What this catches that Mocket does not".

Worth recording for the comparison chapter: `FaultController.injectFault`,
`crashNode`, `restartNode` and `StateMonitor.reportInconsistency` are
**empty method bodies**. The `-faults` flag documented in Mocket's README
is not implemented. Mocket is a tool demo, and its fault-injection story is
aspirational.

## The file formats

**`.node`** — one line per state:

```
<fingerprint> <dot label>
```

The fingerprint is TLC's 64-bit state fingerprint, printed signed, so it may
start with `-`. The label is the full state as `/\ var = value` conjuncts
with `\n` and `\\` as literal two-character escapes.

**`.edge`** — one line per test case, alternating state and action:

```
s0 Action1 s1 Action2 s2 ... ActionN sN
```

## The central problem: no action parameters

An edge carries the action's *name* and nothing else:

```
-3742286647764812526 -> -6075615303733823967 [label="TimerSendSVC"];
```

Which replica's timer fired? Which message was consumed? Not recorded.
Mocket states the problem in its own source (`path/raft/GraphImpl.java`):

> TLC cannot dump action parameters to dot files for now, so we must get
> them by comparing states.

So every action needs a rule that reads its parameters out of the
before/after state pair. `src/view_change/action.rs` and
`src/state_transfer/action.rs` are those rule tables, and they are the one
genuinely spec-specific piece of this crate.

Most actions leave **two independent traces** — a primed `rep_*` variable at
one replica index, and a bag delta whose `dest`/`source` names the same
replica — so `recover` derives the replica from one and asserts the other
agrees. A rule that has drifted from the spec then fails loudly instead of
mis-attributing an action and reporting the mismatch as an implementation
bug.

`VR_INC_RESEND.tla`:

| Action | Recovered from |
|---|---|
| `TimerSendSVC` | `rep_view_number[r]` moved; cross-checked against the broadcast SVC's `source` |
| `ReceiveHigherSVC` / `ReceiveHigherDVC` | consumed message's `dest`; cross-checked against `rep_view_number` |
| `ReceiveMatchingSVC` | **bag only** — consumed SVC's `dest` |
| `ResendSVC` | **bag only** — new SVC's `source` and `dest` |
| `SendDVC` | `rep_sent_dvc[r]` → TRUE |
| `ReceiveMatchingDVC` | consumed DVC's `dest` |
| `SendSV` | `rep_sent_sv[r]` → TRUE |
| `ReceiveSV` | consumed `StartView`'s `dest` |
| `ReceiveClientRequest` | `rep_log[r]` grew; operation from the appended entry |
| `ReceivePrepareMsg` / `ReceivePrepareOkMsg` | consumed message's `dest` |
| `ExecuteOp` | `rep_commit_number[r]` moved |

`VR_STATE_TRANSFER.tla` needs its own table, not a copy. Where it differs:

| Action | Recovered from |
|---|---|
| `ReceiveHigherSVC` / `ReceiveHigherDVC` | same two signals, but the view *jumps* to `m.view_number` instead of incrementing |
| `ReceiveMatchingDVC` | **bag only** — this spec dropped `rep_recv_dvc`, so the action leaves no other trace |
| `SendSV` | `rep_sent_sv[r]` → TRUE; `rep_view_number` is `UNCHANGED` here |
| `SendGetState` | `rep_status[r]` → `StateTransfer`; cross-checked against the new `GetState`'s `source` |
| `ReceiveGetState` | **bag only**, and from the *sent* `NewState`'s `source` — see below |
| `ReceiveNewState` | consumed `NewState`'s `dest`; cross-checked against `rep_status[r]` → `Normal` |
| `ResendSVC` | absent from this spec |

### `ReceiveGetState` needs a rule shape the other spec never requires

Every other receive action names its replica through the consumed
message's `dest`. `GetState` is the exception, because `SendGetState`
addresses it to nobody:

```tla
/\ SendOnce([type |-> GetStateMsg, ..., dest |-> AnyDest, source |-> r])
```

`AnyDest` is a modelling device — one bag entry that whichever replica the
checker picks may claim. So `r` has to come from the `NewState` the action
*sends*, whose `source` is the responder.

### Why counts, not membership

`ReceiveMatchingSVC` and `ResendSVC` change **no** `rep_*` variable at all
(and in `VR_STATE_TRANSFER.tla` there are three such actions, since
`ReceiveMatchingDVC` and `ReceiveGetState` join them):

```tla
ReceiveMatchingSVC ==
    ...
    /\ Discard(m)
    /\ UNCHANGED << rep_state_vars, rep_vc_vars, aux_vars, replicas, no_prog_vars >>
```

They are recoverable only from the bag, and only because the bag tracks
counts. `Discard` decrements a message from 1 to 0 and **leaves the key in
the domain**:

```
before: [... dest |-> 1, source |-> 2] :> 1
after:  [... dest |-> 1, source |-> 2] :> 0
```

A membership-based comparison — which is what Mocket's
`findConsumedMessage` performs — sees no change whatsoever across either
action. Those zero-count entries are also what `SendDVC`'s quorum check
counts, which is the same fact behind the SVC-credit bug fixed in
`vsr-view-change`.

### What differs from the Raft/ZooKeeper samples

Mocket's own node reader does `str.substring(str.indexOf("messages"))` and
asserts exactly seven conjuncts. Our specs print `rep_sent_dvc` first and
have seventeen and fifteen variables, so none of the Java parsing carries
over even as a starting point. `src/tla.rs` parses the grammar properly
instead, which costs about the same and works for both our specs unchanged.

One more shape to handle that the samples never produce: `NewState`'s log
is built as `[on \in m.op_number+1..rep_op_number[r] |-> rep_log[r][on]]`,
a function whose domain does *not* start at 1, so TLC prints it as
`(3 :> [operation |-> v1] @@ 4 :> ...)` rather than as a sequence. Both the
reader and the abstraction function have to match, or the bag comparison
fails on a formatting difference rather than a real one.

Two other differences, both in our favour:

- **`VIEW view` does not strip the dump.** Every variable is in the label,
  including `aux_*` and `no_progress`. The oracle can be total.
- **Replica ids `1..3` make TLC print per-replica functions as tuples** —
  `rep_status = <<Normal, ViewChange, Normal>>` — rather than Raft's
  `(s1 :> Follower @@ ...)`. Both forms occur in our states (`messages` uses
  `:>`/`@@`), so both are parsed.

## Making the implementation single-step

TLC produces one state per `Next` disjunct, and a generated path names each
as its own step. Our ports originally ran to **local quiescence** per call:
`try_start_view_change` performed `ReceiveMatchingSVC` *and then*
`maybe_send_dvc`, so one call crossed a state the path names, and the
comparison failed spuriously.

Both crates now expose each disjunct as its own step —
`step_deliver`, `step_send_dvc`, `step_send_sv`, `step_execute_op`,
`step_retry_deferred` — with `run_to_quiescence` firing them until none is
enabled. `handle_message` is `step_deliver` + `run_to_quiescence`, so
production behaviour is unchanged. The lazy form is also the more faithful
one: each of these is a separate disjunct the checker schedules freely.

## The oracle

`abstract_state` renders the whole world back into a TLA+ state and
compares it to TLC's, naming the variable and replica that diverged.
**Thirteen of `VR_INC_RESEND.tla`'s seventeen variables** are compared, and
**eleven of `VR_STATE_TRANSFER.tla`'s fifteen**: every `rep_*`, plus
`messages` and `replicas`. The four left out in each — `aux_svc`,
`aux_client_acked`, `no_progress`, `no_progress_ctr` — are the ones both
`MAPPING.md` files already identify as model-checking scaffolding. Nothing
that describes the protocol is skipped.

Two limits of the view-change abstraction, stated plainly because they
bound what replay can ever catch there:

- The spec's log entries are `[view_number, operation, client_id]` with
  `client_id` always `Nil`. `vsr-view-change::LogEntry` also carries a real
  `client_id` and a `request_number` for the de-duplication the spec
  excludes. Those fields are unrepresentable in the spec, so a bug confined
  to them is invisible here and must be caught by the crate's own tests.
- `rep_peer_op_number` is a total function over all replicas in the spec
  including `r` itself; the port omits that self-entry because it is
  provably never written, and the abstraction renders it back as `0`.

The state-transfer abstraction has no such limit on log entries:
`LogEntryType == [operation: Values]` is one field, so every field the port
stores is compared.

### `AnyDest`: the one place the two models genuinely disagree

The spec asks *one* unnamed replica for state, via `SendOnce` with
`dest |-> AnyDest`. The port broadcasts an identical `GetStateMsg` to every
peer, because a point-to-point transport has no "leave it unaddressed"
primitive — which is what the spec's own comment says the alternative is.
Compared naively, `messages` would diverge the moment state transfer
starts: one bag entry against `ReplicaCount - 1`.

The driver reconciles it, which is what an abstraction function is for: a
`GetState` keys to a `dest |-> AnyDest` record and is inserted **only if
absent**, matching `SendOnce` and collapsing the broadcast copies into the
spec's single entry. A consequence worth stating, because it removes a
worry the port's own documentation raises: since the driver delivers that
single `GetState` to exactly the replica the path names, only one
`NewState` is ever produced during a replay, so the "extra replies" the
broadcast could generate never materialise and `messages` stays comparable
throughout.

The message bag lives in the driver (`World::bag`), not in the replicas.
This makes each replica's own `deferred` buffer unused during replay, which
is correct rather than redundant: retention is a property of the network
model, and in replay the driver *is* the network. A replica's `deferred` is
what a real deployment needs when there is no driver.

## Reproducibility

TLC picks its fingerprint function at random per run, so two runs of the
same model produce different state ids — and therefore a different walk
order in `path_generator.py` and a different suite. `generate.sh` passes
`-fp 0` and `-workers 1` for this reason: with several workers the order
states reach the dump depends on thread scheduling. Two runs of the same
model now produce byte-identical `.node` and `.edge` files, which is the
precondition for comparing one suite against another at all.

## Results

Every row below was generated and replayed end to end. `ReplicaCount = 3`
throughout; `SVOTL` is `StartViewOnTimerLimit`.

| model | states | .dot | paths | steps | complete | generate |
|---|---|---|---|---|---|---|
| VC, `Values={}`, SVOTL=1 | 1,582 | 5.6 MB | 2,743 | 23,808 | 470 (17%) | 6 s |
| VC, `Values={v1}`, SVOTL=1 | 52,635 | 282 MB | 42,324 | **509,744** | 7,520 (18%) | 59 s |
| ST, `Values={v1,v2}`, SVOTL=1, in-flight ≤ 4 | 139,203 | 746 MB | 178,510 | 3,595,023 | **0** | 150 s |
| ST, `Values={v1,v2}`, SVOTL=1, in-flight ≤ 7, ≤ 16 msgs | 315,294 | 1.6 GB | 698,777 | **10,688,628** | 156 | 432 s |

**Every path in every row replays with no divergence** — including all
698,777 state-transfer paths and their 10,688,628 steps, which took 7
minutes and peaked at 10 GB. The second row is the one that matters there: it covers normal
operations as well as view changes, so `ReceiveClientRequest`,
`ReceivePrepareMsg`, `ReceivePrepareOkMsg` and `ExecuteOp` are exercised
and the oracle compares real log contents rather than the empty logs of
the first row.

### The bound that controls state explosion is the one that suppresses the behaviour under test

The third row is a result of a different kind. 3.6 million generated
steps, and **`SendGetState`, `ReceiveGetState` and `ReceiveNewState`
appear in none of them** — the state transfer sub-protocol, the entire
point of that specification, is not reached.

The reason is specific, and it is a property of the bound rather than of
the protocol. `SendGetState` requires a replica to be at least two
operations behind *and* to see a `Prepare` from a higher view, so one
replica has to sit out an entire view change while operations accumulate.
Every message broadcast to that replica and never delivered stays
permanently in flight: the `Prepare` it missed, two `StartViewChange`s,
the `StartView`, the next view's `Prepare`. That is five held messages
before the `GetState` itself, so the scenario cannot happen below an
in-flight high-water mark of six. A bound of four prunes the branch before
the gap can open.

Raising it to seven reaches state transfer — the fourth row — and covers
**all fifteen actions**, `SendGetState` (652), `ReceiveGetState` (422) and
`ReceiveNewState` (156) among them. But the graph is 2.3× the states and
3× the steps for it, and the run needs 4.7 GB in `path_generator.py`
against 17 GB of RAM. So the lever that best controls state explosion is
also the one that suppresses the behaviour under test, and the threshold
is sharp rather than gradual: at four, no amount of generation reaches the
sub-protocol; at seven, 0.0115% of them do.

That last number is worth sitting with. Ten million generated steps, and
the sub-protocol the specification exists to describe accounts for 1,230
of them — 652 `SendGetState`, 422 `ReceiveGetState`, 156
`ReceiveNewState`. Edge coverage spends its budget where the graph is widest, not
where the protocol is most interesting, and there is nothing in the method
that steers it otherwise. A coverage number from a bounded model says as
much about the bound as about the implementation.

Peak memory for the second row was 2.9 GB, essentially all of it
`path_generator.py` holding the graph in networkx — TLC itself is
comfortable. That is the practical ceiling to plan against.

The recovered `(action, replica)` distribution is self-validating: `SendSV`
occurs only at r2 (`Primary(2) = 2`), `ReceiveMatchingDVC` and
`ReceiveHigherDVC` only at r2 (DVCs are addressed to the primary),
`ReceiveSV` at r1 and r3 but never r2, and `TimerSendSVC` never at r1
(excluded by `~IsPrimary(r)` in view 1). Nobody wrote those constraints
down; they fall out of the state diff.

### The oracle detects the bug it should

Re-injecting the SVC-credit bug (the missing
`svc_received.insert(m.source)` in `ReceiveHigherSVC`) and replaying:

```
passed 323/2743 paths (2312 steps)
failed 2420:

path 5 step 3 (SendDVC(r1)): the spec fires SendDVC(r1) here, but the
implementation's guard rejects it
  leading sequence:
      0. TimerSendSVC(r2)
      1. ReceiveHigherSVC(r1) consuming StartViewChange from r2
```

Two steps to the minimal counterexample. The hand-written regression test
for the same bug needed someone to *think of* the down-primary scenario
first; replay found it from a two-step prefix with no scenario design at
all.

On the larger suite the same injection fails **36,987 of 42,324 paths**
(87%), still localising to a two-step prefix.

### And a bug it provably cannot detect
<!-- This section is one row of the matrix in ../COMPARISON.md. -->

The other side of the comparison, and the more interesting one. Removing
the *message-retention* fix — so that a `Prepare` or `PrepareOk` arriving
ahead of its predecessor is dropped instead of held — changes nothing:

```
passed 42324/42324 paths (509744 steps)
no divergences
```

The hand-written tests catch it immediately
(`a_prepare_that_overtakes_its_predecessor_is_retained_not_dropped`).
Replay is blind to it, and not by accident. Instrumenting a run:

```
43,723 steps replayed; max messages ever held in a replica's own
retention buffer: 0
```

**Zero.** The driver owns the bag, so it only ever offers a replica a
message at a point where the path says the action fires — which means the
guard passes, which means the replica is never asked to hold anything. Its
retention machinery is bypassed entirely.

This generalises past this one bug, and it is the sharpest limitation of
model-checking-guided testing as Mocket frames it: **the harness supplies
the environment the specification models, so the implementation's own
handling of that environment goes untested.** `messages` is not incidental
scaffolding — it is the network model, and a real implementation has to
provide it. A generated suite tests the implementation *given* a correct
network; it cannot test whether the implementation builds one. Anything the
spec models as environment — message retention, reordering tolerance,
duplicate suppression — sits in that blind spot.

A driver could be built to close it, by offering messages in an arbitrary
order and requiring the replica to buffer what it cannot yet use. That is a
different and weaker-fidelity oracle, since it no longer replays the
checker's schedule, and it is exactly the job the hand-written tests are
doing today. The two approaches are complementary rather than ranked, which
is the honest conclusion:

| bug class | hand-written | replay |
|---|---|---|
| protocol logic under an adversarial schedule (SVC credit) | needs the scenario to be imagined | found in 2 steps, no design |
| a variable no invariant constrains (`rep_last_normal_view`) | missed unless someone asserts on it | found, named, localised |
| environment handling the spec abstracts away (retention) | found immediately | **provably invisible** |

### A third case: state the invariants do not constrain

Dropping the `rep_last_normal_view` assignment from
`vsr-state-transfer`'s `ReceiveNewState`:

```
16 of 90 paths diverged; first:
path 0 step 15 (ReceiveNewState(r3) consuming NewState from r1):
rep_last_normal_view diverged
    spec: <<2, 2, 2>>
    impl: <<2, 2, 1>>
```

Sixteen paths — exactly the sixteen that complete a transfer. What makes
this case interesting is that `rep_last_normal_view` appears in **none** of
the spec's three invariants (`AcknowledgedWritesExistOnMajority`,
`NoLogDivergence`, `CommitNumberNeverHigherThanOpNumber`). TLC would not
flag it; a hand-written test that checks the declared invariants would not
either. It is caught here only because the oracle compares the whole state
rather than a chosen predicate over it — which is the concrete argument for
full-state comparison over the annotated-variable comparison Mocket's
instrumentation can manage.

## Bounding the model

TLC on the spec's published constants (`Values = {v1, v2}`,
`StartViewOnTimerLimit = 2`) passed **1.6 GB of `state.dot` without
terminating**. The bag is what explodes: `Discard` never removes a key, so
`messages` grows monotonically and every delivery interleaving is a
distinct state.

`generate.sh` bounds the model with a TLA+ state constraint rather than by
capping the dump:

```tla
GenerationBound ==
    /\ Cardinality(DOMAIN messages) <= MaxMessages
    /\ \A r \in replicas : rep_view_number[r] <= MaxView
    /\ \A r \in replicas : rep_op_number[r] <= MaxOps
```

TLC writes breadth-first, so truncating the dump at N bytes would yield a
*shallow* prefix — every short behaviour and no completed view change
carrying a non-trivial log. Bounding `|DOMAIN messages|` prunes width
instead, cutting interleavings while leaving `SendSV`, `ReceiveSV` and
`SendGetState` reachable. Every generated path stays a complete spec
behaviour within a bound that fits in one line of prose, which is what a
coverage claim in the thesis needs. `--max-dot-gb` remains only as a
safety valve that aborts rather than filling the disk.

The general point stands regardless: **model-checking-guided testing
inherits the model checker's state explosion, and then pays for it again
in the graph dump.** Any claim about coverage has to name the bounded
model that was actually generated, never the specification.

## What this catches that Mocket does not

| | Mocket | `vsr-replay` |
|---|---|---|
| State compared | `@MocketVariable`-annotated fields | 13 of 17 variables, whole cluster |
| Message bag | not modelled | modelled with counts, compared directly |
| Action parameters | per-action rules, membership-based diff | per-action rules, count-based diff, cross-checked |
| Missing action detected by | socket timeout (12s default) | the guard returning false, immediately |
| Determinism | real nodes, real sockets, real races | in-process, single-threaded, replayable |
| Instrumentation needed | javaagent + source annotations | none |

And what it gives up, which belongs in the comparison just as much:
everything below the abstraction. Serialization, persistence, real sockets,
thread interleavings, timer behaviour, partial writes — all outside the
spec, so all outside this oracle. Mocket's design pays a great deal for the
ability to catch those, and then does not implement the fault injection that
would exercise them.

## Coverage gaps that are properties of the model, not the tooling

`ResendSVC` never appears in any view-change suite generated so far, and
the reason is worth working out rather than guessing at, because it is not
the obvious one. Its guard is

```tla
RequiresResend(r, peer) ==
    /\ ~\E m : SVC, dest = peer, source = r, view = View(r), messages[m] = 1
    /\ ~\E m : SVC, dest = r, source = peer, view = View(r)
```

— r's own `StartViewChange` to `peer` must already have been *delivered*,
and `peer` must never have sent one back at that view. The second conjunct
is the hard one. A peer that reaches `ViewChange` at view `V`, by any
route, broadcasts its own SVC at `V`. The only way it consumes r's SVC
without answering at `V` is `ReceiveHigherSVC` while **two or more views
behind**: increment mode moves it to `View(peer) + 1`, which is still below
`V`, so it answers at the wrong view and the conjunct holds.

So `ResendSVC` needs a view spread of at least two — which
`StartViewOnTimerLimit = 1` makes impossible, since views then only ever
span `{1, 2}`. It is not about message loss at all. `SVOTL = 2` should
reach it, and `tests/replay_test.rs` asserts the gap by name so that the
day a model covers it, the test says so.

That is the general shape of the thing: **a generated suite covers what the
bounded model reaches, and nothing else.** With `Values = {}` the four
normal-operation actions were uncovered and the oracle never compared a log
entry; with `Values = {v1}` they are covered. Neither fact says anything
about the tooling — only about which model was generated. This is why every
row of the results table names its bound, and why the tests assert the gaps
by name rather than reporting a percentage.

## Running it

```bash
# View changes and normal operations
scripts/generate.sh --spec view-change --values '{v1}' --out /tmp/vc
cargo run --release -p vsr-replay --example replay -- \
    /tmp/vc.node /tmp/vc.edge 3 ReceiveSV

# State transfer, bounded so that the sub-protocol is still reachable
scripts/generate.sh --spec state-transfer --values '{v1,v2}' \
    --max-in-flight 7 --max-messages 16 --out /tmp/st
cargo run --release -p vsr-replay --example replay-st -- \
    /tmp/st.node /tmp/st.edge 3 ReceiveNewState

# Or just replay the committed fixtures
cargo test -p vsr-replay

# Cut a new fixture out of a generated suite
scripts/make-fixture.py /tmp/vc tests/fixtures/view_change ReceiveSV 90 16
```

`generate.sh --help` lists every bounding option. `--max-in-flight` is
usually the one to reach for: `--max-messages` caps how many distinct
messages may ever exist, so a long behaviour trips it even when only two
are in flight at once, whereas `--max-in-flight` caps only simultaneity —
which is what drives the interleaving count — and lets a behaviour run to
completion.
