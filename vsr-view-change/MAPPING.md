# Mapping `VR_INC_RESEND.tla` to Rust

This document is the spec-wide companion to the per-module doc comments in
`src/`. Read those first for the "how" of each piece; this is the "why",
gathered in one place, plus a checklist connecting every TLA+ definition to
where (or whether) it lives in Rust.

## 1. The core shift: global state machine -> per-node state machine

TLA+ specifies a **closed system**: one `Init`/`Next` pair whose state is
the *whole cluster* (`rep_status`, `rep_log`, ... are all functions
`replicas -> ...`), stepped one global action at a time, nondeterministically
chosen by the model checker among every replica and every pending message.

An implementation instead has to be an **open system**: N independent Rust
processes, each running one [`replica::Replica<Op>`], reacting only to the
messages and timers *it* actually receives, with no shared memory and no
oracle picking which action fires next. Concretely:

- Every `rep_x[r]` becomes a field `self.x` on `Replica`.
- Every `\E r \in replicas : ...Next-clause...` becomes a method on
  `Replica` that the embedding application calls when the corresponding
  real-world event happens (a message arrives, a timer fires).
- The spec's single `Next == A \/ B \/ ...` disjunction has no single
  counterpart; instead there's one method per disjunct
  (`on_prepare`, `on_start_view_change`, `on_timer_start_view_change`, ...).

This is *the* structural translation, and it is why the crate cannot be "the
spec transliterated" — an open, per-node reactive design and a closed,
globally-stepped model are different shapes by necessity, not by choice.

## 2. Definition-by-definition mapping

| TLA+ | Rust | Notes |
|---|---|---|
| `ReplicaCount` | `Replica::new(replica_count, ...)` ctor arg | |
| `Values` | type parameter `Op` | generalized rather than a fixed constant set |
| `Normal`, `ViewChange` | `types::Status` | |
| `PrepareMsg`, ..., `StartViewMsg` (constants) | `message::Message` variants | |
| `Nil` | `Option<T>` / just absent, contextually | `client_id: Nil` in the spec maps to a real `ClientId` we choose to populate (see §3) |
| `replicas` | `Vec<ReplicaId>` (`peers` field) + implicit `1..=replica_count` | |
| `messages` (bag) | `transport::Transport` trait + `harness::QueueTransport` for *delivery*; `Replica::deferred` for *retention* | see §4 |
| `rep_status` .. `rep_recv_dvc` | `Replica` fields | 1:1, see `replica.rs` header table |
| `no_progress`, `no_progress_ctr`, `NoProgressChange` | *not modeled* | liveness-testing scaffolding for TLC only; see §5 |
| `aux_svc`, `StartViewOnTimerLimit` | *not modeled* | state-space limiter for TLC only |
| `aux_client_acked` | `Committed<Op>` returned from `advance_commit` | repurposed as a real "what just got committed" signal instead of a checker bookkeeping var; see §3 |
| `Init` | `Replica::new` / `Cluster::new` | |
| `ReceiveClientRequest` | `Replica::on_client_request` | |
| `ReceivePrepareMsg` | `Replica::try_prepare`, via `handle_message` | |
| `ReceivePrepareOkMsg` | `Replica::try_prepare_ok`, via `handle_message` | |
| `ExecuteOp` | `Replica::advance_commit` | generalized to drain all committable ops per call, see doc comment |
| `TimerSendSVC` | `Replica::on_timer_start_view_change` | caller must supply the actual timer |
| `ReceiveHigherSVC` | `Replica::on_start_view_change` (branch) | folded into one dispatcher, see §6 |
| `ReceiveMatchingSVC` | `Replica::on_start_view_change` (branch) | |
| `ResendSVC` | `Replica::poll_resend_svc` | reformulated around local knowledge instead of bag inspection, see §4 |
| `SendDVC` | `Replica::maybe_send_dvc` (private) | invoked opportunistically, not as a standalone public step; see §6 |
| `ReceiveHigherDVC` | `Replica::on_do_view_change` (branch) | |
| `ReceiveMatchingDVC` | `Replica::on_do_view_change` (branch) | |
| `SendSV` | `Replica::maybe_send_sv` (private) | same as `SendDVC` |
| `ReceiveSV` | `Replica::on_start_view` | |
| `Next` | *no single counterpart* | see §1 |
| `Spec`, `LivenessSpec` | *not modeled* | these are TLC entry points, not runtime artifacts |
| `NoLogDivergence` | `harness::no_log_divergence` | cross-replica, so lives in the test harness; see §5 |
| `AcknowledgedWritesExistOnMajority` | `harness::acknowledged_write_on_majority` | reshaped to take an explicit op number, since `aux_client_acked` isn't modeled |
| `AcknowledgedWriteNotLost` | *not ported* | alternate form of the above for a scenario (total replica loss) this spec/crate doesn't model |
| `NoReplicaMoreThanOneViewAheadOfMajority` | `harness::no_replica_more_than_one_view_ahead_of_majority` | |
| `ReceivedDVCsAllSameView` | `harness::received_dvcs_all_same_view` | spec marks this as expected-to-fail; kept as an opt-in check, not run by default |
| `TestInv` | *not ported* | placeholder (`== TRUE`) in the spec itself |
| `ConvergenceToView`, `OpEventuallyAllOrNothing`, `Liveness` | *not ported* | see §5 |
| `symmValues`, `Permutations(Values)` | *not applicable* | TLC-only state-space-reduction hint |

## 3. Places the port is *more* than a 1:1 copy

The spec explicitly excludes several things "not needed at this point in
the analysis": commit messages, state transfer, the client table, replica
recovery, client recovery, reconfiguration, and "any optimizations." This
crate keeps that same scope — none of those are implemented — but two spots
needed a small amount of real substance layered on top of the ported logic
to be usable at all, and both are called out loudly in code comments so
they're never mistaken for "part of the spec":

- **Client request de-duplication** (`Replica::last_request_number`). The
  spec's `v \notin DOMAIN aux_client_acked` guard on `ReceiveClientRequest`
  exists only to stop the model checker re-exploring the same value twice,
  not as a protocol mechanism — the spec has no client table by design. A
  real primary does need to recognize retried requests, so a minimal
  `(client_id, request_number) -> highest seen` map was added. It affects
  nothing about how `Prepare`/`PrepareOk`/view-change messages flow.
- **`Committed<Op>` return value.** The spec's `ExecuteOp` is a structural
  no-op on application state (`aux_client_acked' = [...EXCEPT ![op] =
  TRUE]` — just a checker flag). `advance_commit` instead returns the newly
  committed log entries so an embedding application has something to
  actually apply. The replication/commit *logic* that decides how far to
  advance is an unmodified port of `IsCommitted`/`ExecuteOp`.

## 4. The message bag: the single biggest representational gap

TLA+'s `messages : Message -> Nat` is shared, globally-inspectable state.
Several actions depend on that in ways a point-to-point network cannot
replicate:

- **`SendDVC`'s quorum check** counts matching `StartViewChangeMsg` entries
  directly in the bag. A real replica cannot query "the network" for how
  many `SVC`s are outstanding; it can only remember what it has itself
  received. `Replica::svc_received` (a `HashSet<ReplicaId>`, no TLA+
  variable behind it) exists purely to make this check local.
- **`ResendSVC`'s `RequiresResend`** decides "resend to `peer`" by proving,
  from the bag, that no copy will ever be delivered — a fact only the
  perfect-information model checker can know. `Replica::poll_resend_svc`
  instead resends unconditionally to every peer not yet acknowledged
  (`svc_received`), on a caller-driven poll/timer. This is weaker
  information but a correct, idempotent replacement: an already-received
  `SVC` is simply re-received (`ReceiveMatchingSVC` is naturally
  idempotent), so over-sending is harmless, only wasteful.
- **Nondeterministic delivery.** The bag models loss, duplication, and
  reordering "for free" by simply letting the checker choose not to (or to
  repeatedly) fire a receive action for a given bag entry. `Transport` is
  deliberately just a `send` primitive with no built-in delivery
  guarantee, so any of those behaviors can be implemented underneath it;
  `harness::QueueTransport` implements the simplest policy (deliver
  everything once, in order, minus whatever `Cluster::partition`
  withholds) as a base case for tests.
- **Retention.** The half of the bag's semantics that is *not* about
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
