# Model-generated vs. hand-written testing, measured

Two testing strategies over the same two implementations of Viewstamped
Replication, plus the regression tests that came out of reviewing them.
The question is not which is better. It is what each can and cannot see,
and why.

## The three approaches

| | schedule | oracle | crate |
|---|---|---|---|
| **replay** | the model checker's, read from a generated `.edge` file | the whole TLA+ state, every variable, compared to TLC's | `vsr-replay` |
| **adversarial** | its own, from a seed: reorder, duplicate, withhold, pause a minority | the invariants and liveness properties the spec declares | `vsr-schedule` |
| **regression** | hand-picked scenarios | hand-written assertions | each port's `tests/` |

They differ in one structural way that turns out to explain most of the
results. **Replay owns the network; the adversarial strategy gives it to
the implementation.** Replay delivers a message exactly where the
generated path says the corresponding action fires — so the guard passes,
and the replica is never asked to hold anything it cannot yet use.
Instrumented over 43,723 replayed steps, the maximum number of messages
ever held in a replica's own retention buffer is **zero**.

## The matrix

`scripts/bug-matrix.sh` produces this. Each bug is one hunk in
`bugs/*.patch`, applied with `git apply` and reverted afterwards, so what
was injected is exact rather than described.

| bug | replay | adversarial | regression |
|---|---|---|---|
| `vc-svc-credit` | **caught** — 36,987 of 42,324 paths | **caught** — 4,923/20,000 seeds, first at 13, **1 step** | caught |
| `vc-retention` | *missed* | **caught** — 1/20,000 seeds, first at 9753, 9 steps | caught |
| `st-last-normal-view` | **caught** — 156 of 698,777 paths (16 of the 90 fixture paths) | *missed* | *missed* |
| `st-newstate-splice` | *missed* | *missed* | *missed* |

Control, with no bug injected: every arm reports nothing. The adversarial
arm sweeps 20,000 seeds per target in under half a second.

## What each row says

### `vc-svc-credit` — both catch it, by different means

`ReceiveHigherSVC` fails to credit the `StartViewChange` that triggered it
toward the DoViewChange quorum. The consequence is a view change that
never completes.

It violates **no safety invariant**. Replay sees it because its oracle is
per-step and structural — "the spec fires `SendDVC` here and your guard
refuses" — which is a thing the declared invariants cannot express. The
adversarial arm sees it only because its second oracle is
`ConvergenceToView`, and only when a replica is paused: in a
fully-connected cluster of three, a replica that joins a view change by
`ReceiveHigherSVC` always receives a *matching* SVC from the third replica
afterwards, which **is** credited, so the missing credit never matters.
With `no_progress` modelled the counterexample collapses to **one step**.

The first lesson of the exercise is therefore about oracles, not
schedules: a liveness bug is invisible to an invariant checker, and the
comparison would have been rigged in replay's favour had the adversarial
arm not been given a convergence check.

### `vc-retention` — replay cannot see it, and that is structural

A `Prepare` or `PrepareOk` that overtakes its predecessor must be held,
not dropped; the spec's message bag holds it and re-offers it when the gap
closes. Remove that and replay reports **no divergence over 509,744
steps**, while the adversarial arm finds it and shrinks to nine steps:

```
0. request  r1       4. deliver  r3[1]   ← the overtaking Prepare
1. deliver  r2[0]    5. deliver  r2[0]
2. deliver  r1[0]    6. commit   r1
3. request  r1       7. deliver  r1[0]
                     8. commit   r1
OpEventuallyAllOrNothing: acknowledged value "v2" is on [1, 2]
but not on all 3 replicas that can make progress
```

This is not a gap to be closed by generating more paths. **The harness
supplies the environment the specification models, so the implementation's
own handling of that environment goes untested.** `messages` is not
incidental scaffolding — it is the network model, and a real
implementation has to provide one. A generated suite tests the
implementation *given* a correct network; it cannot test whether the
implementation builds one. Retention, reordering tolerance and duplicate
suppression all sit in that blind spot.

Note also which oracle caught it: not a safety invariant, but
`OpEventuallyAllOrNothing`, the spec's *other* liveness property. A
committed value ending up on a majority but not on everyone satisfies
`AcknowledgedWritesExistOnMajority` perfectly well.

### `st-last-normal-view` — only a full-state oracle sees it

`ReceiveNewState` leaves `rep_last_normal_view` unset. Replay names the
variable and localises it:

```
path 0 step 15 (ReceiveNewState(r3) consuming NewState from r1):
rep_last_normal_view diverged
    spec: <<2, 2, 2>>
    impl: <<2, 2, 1>>
```

The adversarial arm and the regression tests both miss it, and for the
same reason: `rep_last_normal_view` appears in **none** of the spec's
declared invariants. TLC would not flag it either. It is caught only
because replay compares the whole state rather than a chosen predicate
over it — which is the concrete argument for full-state comparison over
the annotated-variable comparison Mocket's instrumentation can manage.

### `st-newstate-splice` — nobody catches it

The bounds guard on `ReceiveNewState`'s log splice is removed, and all
three arms stay silent. That guard defends against a case the
specification leaves *undefined* (`rep_log[r][on]` outside its domain when
a replica's log is shorter than the transfer's `first_op`), reachable only
through a deferred `NewState` whose `first_op` derives from a commit
number a later `StartView` has since undercut.

A defensive guard against a condition the specification does not define
cannot be validated by testing against that specification. This is worth
stating plainly rather than leaving as an empty cell: the row is not a
failure of either method, it is a limit of the whole approach.

## Coverage is a property of the bound, not of the method

The generated arm only covers what the bounded model reaches, and the
bounds interact with the protocol in ways worth reporting:

- **`ResendSVC` is unreachable in any view-change model generated so far.**
  Not because messages are never lost — the reason is sharper.
  `RequiresResend` needs a peer that consumed r's `StartViewChange`
  without answering at r's view, which under increment mode means a peer
  two or more views behind. `StartViewOnTimerLimit = 1` caps the view
  spread at one, so the guard is unsatisfiable.
- **State transfer needs an in-flight bound of at least six.** A lagging
  replica accumulates five permanently-undelivered messages before its
  `GetState`; below that the branch is pruned and `SendGetState` is
  unreachable at any scale. Above it, the sub-protocol accounts for 1,230
  of 10,688,628 generated steps — 0.0115%. Edge coverage spends its budget
  where the graph is widest, not where the protocol is interesting.
- **The lever that best controls state explosion is the one that
  suppresses the behaviour under test.** That is not a comfortable
  property for a coverage-driven method.

The adversarial arm has no such bounds, and reaches a lagging replica
whenever it withholds a few messages — which costs nothing. It pays for
that in a different currency: it has no idea whether it has covered
anything, and its hit rates vary by three orders of magnitude between bugs
(4,923/20,000 against 1/20,000).

## Fairness, and three things that had to be got right

An unfair comparison would have been easy to produce by accident. Each of
these was found by measurement, after an earlier version reported the
wrong thing:

1. **Withheld messages come back when the network heals.** The spec models
   loss only as "not yet delivered", and claims its liveness properties
   under weak fairness. Demanding convergence after *permanent* loss asks
   for something the specification never states, and the first version of
   the strategy reported those as implementation failures.
2. **A paused minority is excused.** `ConvergenceToView` and
   `OpEventuallyAllOrNothing` are both stated over replicas that can make
   progress, via `CanProgress(r)` and `PausedOrHasOp`. Without modelling
   `no_progress`, `vc-svc-credit` is invisible to the adversarial arm
   entirely.
3. **Healing escalates to a view-change timer only when resending changed
   nothing.** Resends addressed to a paused replica otherwise look like
   activity forever and starve that branch, producing 461 false failures
   in 5,000 seeds.

## A finding about the specification

The adversarial arm surfaced one thing that is neither an implementation
bug nor a testing artefact. `RequiresResend`'s second conjunct is "peer
has never sent me a `StartViewChange` at this view". A replica that joins
a view change by receiving a `DoViewChange` broadcasts its own SVC on the
way in — so it looks, to every peer, like a replica that needs nothing,
even when it is the one replica short of SVC quorum and is the primary of
the new view. Under the spec's weak-fairness assumption this never bites,
because the undelivered SVCs are eventually delivered. Under real loss it
does.

The port previously carried two extra guards on `poll_resend_svc` that the
spec's `ResendSVC` does not have; those are now removed for fidelity, and
they were not the cause.

## A defect no patch injected: a duplicated `StartView`

Sweeping 1,000,000 seeds instead of 20,000 makes the **unmodified**
view-change port fail on two seeds:

```sh
cargo run --release -q -p vsr-schedule --example soak -- view-change 0 1000000
cargo run --release -q -p vsr-schedule --example soak -- view-change 142963 142964
cargo run --release -q -p vsr-schedule --example soak -- view-change 329148 329149
```

| seed | violation | minimal schedule |
|---|---|---|
| 142963 | `OpEventuallyAllOrNothing` | 15 steps |
| 329148 | `AcknowledgedWritesExistOnMajority` (safety) | 16 steps |

Both duplicate a `StartView` that reaches a backup already `Normal` in
that view. `VR_INC_RESEND`'s `ReceiveSV` is enabled for any
`m.view_number >= View(r)`, so the backup reverts to the older log in the
message; the port transcribes that guard. The spec never duplicates a
message, so the guard is safe there and replay cannot see the problem.
`VR_STATE_TRANSFER` guards `ReceiveSV` with "same view only while
`ViewChange`, or a higher view", and `vsr-state-transfer` copies it; its
control is clean over the same million seeds.

`experiments/startview-guard.patch` adopts that guard in
`vsr-view-change`. With it applied (`git apply experiments/startview-guard.patch`):

- the view-change control fails on 0 of 1,000,000 seeds;
- `vc-svc-credit` fails on 244,955 seeds and `vc-retention` on 117, with
  the same first seeds (13 and 9753) and minimal schedules (1 and 9 steps)
  as at 20,000 seeds;
- the port's scenario tests and the replay fixtures still pass.

The patch is kept out of the port so that the matrix above still describes
the implementation the paper replays.

## Conclusion

The two methods are complementary, and the reason is structural rather
than incidental.

Replay inherits the model checker's schedules and its exhaustiveness
within a bound, so it is strong exactly where a bug is a *protocol logic*
error reachable by some interleaving the checker explored — and it can
compare far more than any hand-written assertion, because TLC hands it the
expected state for free. It is blind wherever the specification abstracts
something away, because the harness then supplies that thing itself.

The adversarial strategy owns the environment, so it reaches everything
the specification abstracts, and its counterexamples shrink to something a
person can read. It is blind wherever the specification declares no
property, because its oracle is the specification's own claims and nothing
more.

Neither is a substitute for reviewing the implementation against the
specification by hand: `vc-svc-credit`, `vc-retention` and the
`poll_resend_svc` deviation were all found that way first, and the two
automated methods between them re-found two of the three.
