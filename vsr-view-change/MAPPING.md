# Mapping `VR_INC_RESEND.tla` to Rust

This document is the spec-wide companion to the per-module doc comments. Read those first for the "how" of each piece; this is the "why", gathered in one place, plus a list connecting every TLA+ definition to where it lives in the code.

## Global State Machine to Per-node State Machine

TLA+ specifies a **closed system**: one `(Init, Next)` pair whose state is the _whole cluster_, stepped one global action at a time, non-deterministically chosen by the model checker among every replica and every pending message.

An implementation instead has to be an **open system**: `n` independent Rust processes, each running one `replica::Replica<Op>`, reacting only to the messages and timers _it_ actually receives, with no shared memory and no oracle picking which action fires next. Concretely:

- Every replica state stored as functions in the spec becomes a field of `Replica`.

- Expressions in the form

```tla
\E r \in replicas : <enabling-conditions>
```

become methods on `Replica` that the embedding application calls when the respective event happens.

- The spec's next state formula

```tla
(* VR_INC_RESEND.tla:731 *)

Next ==
    \/ TimerSendSVC
    \/ ReceiveHigherSVC
    \/ ReceiveMatchingSVC
    \/ ResendSVC
    \/ SendDVC
    \/ ReceiveHigherDVC
    \/ ReceiveMatchingDVC
    \/ SendSV
    \/ ReceiveSV
    \/ ReceiveClientRequest
    \/ ReceivePrepareMsg
    \/ ReceivePrepareOkMsg
    \/ ExecuteOp
    \/ NoProgressChange
```
has no single counterpart. Instead, there's one method per disjunct operation.

## Additions

The spec explicitly excludes several features "not needed at this point in the analysis": 

- Commit messages
- State transfer
- Client table
- Replica recovery
- Client recovery
- Reconfiguration
- Optimizations 

This crate keeps the same scope, but two spots needed a small amount of real substance layered on top of the ported logic to be usable at all:

1. **Client request de-duplication**: 

```tla
(* VR_INC_RESEND.tla:293 *)

ReceiveClientRequest ==
    \E r \in replicas, v \in Values :
        \* enabling conditions
        /\ CanProgress(r)
        /\ IsPrimary(r)
        /\ rep_status[r] = Normal
        /\ v \notin DOMAIN aux_client_acked
```
The last condition exists only to stop the model checker re-exploring the same value twice, not as a protocol mechanism, given that the spec has no client table by design. 

A real primary does need to recognize retried requests, so a minimal

```rust
struct Replica {
  ...
  last_request_number: HashMap<ClientId, RequestNumber>,
  ...
}
```
was added. It affects nothing about how protocol messages flow.

2. **`Committed<Op>`**: the spec's `ExecuteOp` is a structural no-op on application state. The ported version instead returns the newly committed log entries so an embedding application has something to actually apply. The replication/commit *logic* that decides how far to advance is an unmodified port of `IsCommitted` and `ExecuteOp`.

## The Message Bag

TLA+'s 

```tla
(* Function of `message -> pending delivery count`*)
VARIABLE messages
```
is shared, globally-inspectable state. Several actions depend on that in ways a p2p network cannot replicate:

### Quorum checks

A quorum check made by `SendDVC` counts entries that match `StartViewChangeMsg` directly in the bag.

A real replica cannot query the network for how many of a certain kind of message are outstanding, it can only remember what it has itself received. To make this check local, every replica carries a

```rust
svc_received: BTreeSet<ReplicaId>
```

### Resending messages

In the spec, `RequiresResend` decides "resend to peer" by proving, from the bag, that no copy will ever be delivered, a fact only the model checker can know.

Replicas instead use the method `poll_resend_svc` to resend unconditionally to every peer not yet acknowledged in `svc_received`, on a caller-driven poll/timer. This is weaker information but a correct, idempotent replacement: an already-received message is simply re-received, so over-sending is harmless, only wasteful.

### Non-deterministic delivery

The bag models loss, duplication, and reordering for free by simply letting the model checker choose not to (or to repeatedly) fire a receive action for a given bag entry. 

In the port, this is facilitated by a `Transport` abstraction, consisting of a `send` primitive with no built-in delivery guarantee, so any of those behaviors can be implemented underneath it.

### Retention

The half of the bag's semantics that is *not* about
  delivery: a message no action's guard is satisfied by does not vanish,
  it stays at its current count and is re-offered whenever local state
  changes. `ReceivePrepareMsg`'s own comment — "Any out-of-order messages
  can be buffered" — is describing this, and this spec's strict-successor
  guards (`m.op_number = rep_op_number[r] + 1`,
  `m.op_number = rep_peer_op_number[r][m.source] + 1`) mean an overtaking
  `Prepare` or `PrepareOk` is genuinely held and delivered later. Since a
  `Transport` receiver has no shared bag to leave messages in,
  `Replica::deferred` models it directly: `handle_message` retains any
  message `Replica::is_deferrable` shows could still be re-enabled, and
  `retry_deferred` re-offers them to a fixed point. `is_deferrable`'s doc
  comment carries the per-type argument for why `StartViewChange`,
  `DoViewChange` and `StartView` are instead provably dead on arrival.
  Without this the port could not replay an arbitrary delivery schedule:
  a legal reordering would lose messages the spec would have delivered,
  showing up as a spurious divergence against any model-checker-derived
  trace.

## 5. What is fundamentally a model-checking artifact, not a protocol

These have **no runtime Rust equivalent**, and shouldn't — they exist so
TLC's exhaustive search terminates and so its liveness proof mode works,
not because a real system needs them:

- `no_progress` / `no_progress_ctr` / `NoProgressChange`: lets TLC explore
  "a minority of replicas stop making progress" as an explicit variable
  *while keeping weak fairness on*, which is a proof-engineering trick
  (see the spec's own "Note on message loss and liveness"). A real system
  either has a replica up or down; there's no "pause" primitive to expose.
- `StartViewOnTimerLimit`, `aux_svc`: pure state-space bounding for a
  timer-triggered action that would otherwise be enabled infinitely often.
- `aux_client_acked` as a *state-space limiter* on `ReceiveClientRequest`
  (distinct from its secondary use tracking acknowledgement for the
  liveness/safety invariants, which §3 addresses).
- `symmValues` / `Permutations(Values)`: tells TLC that `Values` is
  symmetric, cutting the state space it must explore. No analogue when
  there is no state space being explored.
- `ConvergenceToView`, `OpEventuallyAllOrNothing`, `Liveness`, `LivenessSpec`:
  these are temporal-logic liveness properties checked against *all* fair
  executions of the whole model. A single Rust program cannot check "does
  this hold on every fair execution" of a live distributed system — that's
  precisely the kind of claim exhaustive model checking exists for and
  runtime testing cannot substitute for. The closest a Rust test suite can
  get is integration tests that drive a concrete scenario to completion and
  assert convergence *for that run* (see `tests/integration_test.rs`), which
  is evidence, not proof.

If parity with these liveness guarantees matters, the recommended next step
is **not** to hand-simulate more scenarios in Rust, but to port
`harness::Cluster` to [`stateright`](https://docs.rs/stateright), a Rust
explicit-state model checker with the same exhaustive-search character as
TLC (`Model::Init`/`Model::Next` mirror TLA+'s `Init`/`Next` closely, and it
supports both safety and liveness — LTL-style — properties). That would let
the *same* invariants in `harness.rs` be checked exhaustively rather than on
ad hoc executions, closing this gap properly instead of approximating it.
This crate does not attempt that port; it's flagged here as the honest
answer to "how would you get TLC-equivalent guarantees on the Rust code".

## 6. Places where several TLA+ actions became one Rust method

`Next`'s disjuncts are separated only because a TLA+ action is a single
guarded relation; several pairs of them are, semantically, "the same
message arrived, here's what to do depending on how it compares to my
state" — which is naturally one `match`/`if`-chain in Rust, not two
functions:

- `ReceiveHigherSVC` + `ReceiveMatchingSVC` -> `Replica::try_start_view_change`
- `ReceiveHigherDVC` + `ReceiveMatchingDVC` -> `Replica::try_do_view_change`

All five receive actions are reached through the single public
`Replica::handle_message`, which also drives retention (§4); they are not
individually public, because calling one directly would bypass the
deferred-message re-offer and so silently drop messages the spec keeps.

Conversely, `SendDVC` and `SendSV` are *not* exposed as public,
independently-callable steps the way the spec presents them (each freely
selectable by the checker whenever its guard holds). Since their guards are
monotonic conditions on `Replica`'s own state (received-quorum counts) that
only become true as a *result* of `try_start_view_change` /
`try_do_view_change` updating that state, they're invoked automatically at
the end of those handlers (`maybe_send_dvc`, `maybe_send_sv`) rather than
requiring the caller to separately poll "is it time yet?" after every
message. This changes *who* triggers the step, not the guard or the effect.

## 7. Type safety gained (and one thing intentionally left loose)

Rust's type system enforces some things TLA+ leaves to the type
`TypeInvariant`-style definitions (`PrepareMsgType` etc.) and to the
checker to catch as violations rather than compile errors: `Message<Op>` is
a closed `enum`, so `handle_message` is exhaustively matched (a new message
kind added to the spec would fail to compile here until handled, whereas
the spec would need a new disjunct manually added to `Next`); `Status` is a
two-variant enum rather than a `Nat`-typed field that happens to only ever
hold two symbolic constants.

One thing is deliberately left as loose here as it is in the spec:
`Op: Clone` is the only bound placed on the operation type. The spec's
`Values` is an uninterpreted constant set; `NoLogDivergence` only needs
equality, but this crate does not require `PartialEq` on `Replica<Op>`
itself (only the `harness::no_log_divergence` checker does, as a bound on
that function, not on the type). This mirrors the spec's own minimalism
about what an "operation" is.
