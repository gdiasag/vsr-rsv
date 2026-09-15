# Consuming Mocket's generated test cases in Rust

Mocket generates test cases from a TLA+ specification and then executes
them against a **Java** implementation. This crate keeps the first half and
replaces the second.

```
VR_INC_RESEND.tla
      │  tlc -dump dot,colorize,actionlabels
      ▼
   state.dot ──────────────┐
      │  path_generator.py │  Mocket, unchanged
      ▼                    │
 vc.node + vc.edge ────────┘
      │
      │  vsr-replay          ← this crate, replacing Mocket's Java testbed
      ▼
 vsr-view-change::Replica
```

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
before/after state pair. `src/action.rs` is that rule table for
`VR_INC_RESEND.tla`, and it is the one genuinely spec-specific piece of this
crate.

Most actions leave **two independent traces** — a primed `rep_*` variable at
one replica index, and a bag delta whose `dest`/`source` names the same
replica — so `recover` derives the replica from one and asserts the other
agrees. A rule that has drifted from the spec then fails loudly instead of
mis-attributing an action and reporting the mismatch as an implementation
bug.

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

### Why counts, not membership

`ReceiveMatchingSVC` and `ResendSVC` change **no** `rep_*` variable at all:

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
have seventeen variables, so none of the Java parsing carries over even as a
starting point. `src/tla.rs` parses the grammar properly instead, which
costs about the same and works for both our specs unchanged.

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
**Thirteen of the spec's seventeen variables** are compared: all eleven
`rep_*`, plus `messages` and `replicas`. The four left out — `aux_svc`,
`aux_client_acked`, `no_progress`, `no_progress_ctr` — are the ones both
`MAPPING.md` files already identify as model-checking scaffolding. Nothing
that describes the protocol is skipped.

Two limits of the abstraction, stated plainly because they bound what
replay can ever catch:

- The spec's log entries are `[view_number, operation, client_id]` with
  `client_id` always `Nil`. `vsr-view-change::LogEntry` also carries a real
  `client_id` and a `request_number` for the de-duplication the spec
  excludes. Those fields are unrepresentable in the spec, so a bug confined
  to them is invisible here and must be caught by the crate's own tests.
- `rep_peer_op_number` is a total function over all replicas in the spec
  including `r` itself; the port omits that self-entry because it is
  provably never written, and the abstraction renders it back as `0`.

The message bag lives in the driver (`World::bag`), not in the replicas.
This makes each replica's own `deferred` buffer unused during replay, which
is correct rather than redundant: retention is a property of the network
model, and in replay the driver *is* the network. A replica's `deferred` is
what a real deployment needs when there is no driver.

## Results

Pipeline run on `VR_INC_RESEND.tla` bounded to the pure view-change
sub-protocol (`ReplicaCount=3, Values={}, StartViewOnTimerLimit=1`):

| | |
|---|---|
| States / edges | 1,582 / 6,211 (5.8 MB `.dot`) |
| Generated paths | 2,743 |
| Total steps | 23,808 |
| Paths reaching `END_ACTION` | 470 (**17%**) |
| Actions recovered | 23,808 / 23,808, zero failures |
| Paths replayed without divergence | 2,743 / 2,743 |

The recovered distribution is self-validating: `SendSV` occurs only at r2
(`Primary(2) = 2`), `ReceiveMatchingDVC` and `ReceiveHigherDVC` only at r2
(DVCs are addressed to the primary), `ReceiveSV` at r1 and r3 but never r2,
and `TimerSendSVC` never at r1 (excluded by `~IsPrimary(r)` in view 1).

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
all. That contrast is the core of the comparison.

## Why the published model does not fit

TLC on the spec's own constants (`Values = {v1, v2}`,
`StartViewOnTimerLimit = 2`) produced a **1.6 GB `state.dot` and was still
growing** when killed. `path_generator.py` loads the entire graph into a
networkx `DiGraph` in memory, so this is a hard ceiling, not a slow run.

| Model | States | Edges | `.dot` |
|---|---|---|---|
| `Values={v1,v2}`, `SVOTL=2` (as published) | — | — | >1.6 GB, abandoned |
| `Values={v1}`, `SVOTL=1` | 52,635 | 187,795 | 295 MB |
| `Values={}`, `SVOTL=1` (view changes only) | 1,582 | 6,211 | 5.8 MB |

The bag is what blows up: `Discard` never removes a key, so `messages`
grows monotonically and every delivery interleaving is a distinct state.
**Model-checking-guided testing inherits the model checker's state
explosion, and then pays for it again in the graph dump.** Any claim about
coverage has to be read against the bounded model that was actually
generated, not against the specification.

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

`ResendSVC` never appears in the generated suite: no `StartViewChange` is
ever lost in this bounded run, so `RequiresResend` is never satisfied and
TLC never generates the edge. No amount of replaying will exercise it. The
four normal-operation actions (`ReceiveClientRequest`, `ReceivePrepareMsg`,
`ReceivePrepareOkMsg`, `ExecuteOp`) need `Values` non-empty, which costs
52,635 states. `tests/replay_test.rs` asserts exactly this gap, so that the
day a model does cover them, the test notices.

## Running it

```bash
# Regenerate the full suite (needs TLC + Mocket's path_generator.py)
OUT=/tmp/vc vsr-replay/scripts/generate.sh

# Replay it
cargo run --release -p vsr-replay --example replay -- /tmp/vc.node /tmp/vc.edge 3 ReceiveSV

# Or just run the committed 60-path fixture
cargo test -p vsr-replay
```
