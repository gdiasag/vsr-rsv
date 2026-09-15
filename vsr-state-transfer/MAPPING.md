# Mapping `VR_STATE_TRANSFER.tla` to Rust

Companion to `MAPPING.md` (which covers `VR_INC_RESEND.tla`). Read §1 and
§5 of that document first — the global-to-per-node translation and the
account of model-checking-only constructs apply unchanged here and are not
repeated. This document covers what is specific to the state transfer spec.

## 0. Why this is a sibling port, not a new feature on the old one

The request was to add state transfer to a working view-change
implementation. The correct way to satisfy that *strictly* turned out to be
a separate module, because `VR_STATE_TRANSFER.tla` is not
`VR_INC_RESEND.tla` plus three actions. Diffing the two spec files, they
disagree on eleven points:

| | `VR_INC_RESEND.tla` (`vsr-view-change`) | `VR_STATE_TRANSFER.tla` (this crate) |
|---|---|---|
| Adopting a higher view | `rep_view_number' = View(r) + 1` (increment mode) | `rep_view_number' = m.view_number` (jump mode) |
| SVC resend | `rep_sent_svc` variable + `ResendSVC` action + `RequiresResend` | absent entirely |
| `TimerSendSVC` guard | `~IsPrimary(r) /\ NotInPhaseSVC(r)` | `~IsNormalPrimary(r)` |
| DVC bookkeeping | `rep_recv_dvc` variable + `UpdateDVCsTracker` | no variable; bag is queried directly |
| `ValidDvc` | `m.view_number >= View(r)` | `m.view_number = View(r)`, plus `m.dest = r /\ messages[m] = 0` |
| `SendSV` view | recomputed via `HighestViewNumber(r)` | `rep_view_number` `UNCHANGED` |
| `SendSV` last-normal-view | set to the recomputed view | set to `View(r)` |
| `LogEntryType` | `[view_number, operation, client_id, request_number]` | `[operation]` |
| `ReceivePrepareOkMsg` | `m.op_number = rep_peer_op_number[r][m.source] + 1` | `m.op_number > rep_peer_op_number[r][m.source]` |
| `ReceiveMatchingDVC` | no status guard | requires `rep_status[r] = ViewChange` |
| `ReceiveSV` | `m.view_number >= View(r)` | `(= /\ ViewChange) \/ >` |
| Statuses | `{Normal, ViewChange}` | `{Normal, ViewChange, StateTransfer}` |
| Prepare/PrepareOk guards | `rep_status[r] = Normal` (+ `IsPrimary`) | `IsNormalBackup(r)` / `IsNormalPrimary(r)` |
| `ReceivableMsg` | `m.dest = r` | also accepts `m.dest = AnyDest /\ m.source # r` |
| Invariants | 4, incl. `NoReplicaMoreThanOneViewAheadOfMajority` | 4, incl. the new `CommitNumberNeverHigherThanOpNumber`; the "one view ahead" invariant is **dropped** (jump mode makes it false by construction) |

Merging these into one type would mean picking a winner on each row — i.e.
inventing a twelfth protocol that neither spec describes. The two ports
therefore share only definitions that are *textually identical in both spec
files* and carry no behavior: `Primary(v) == 1 + ((v-1) % ReplicaCount)`,
the `ReplicaCount \div 2` quorum arithmetic, and the numeric id aliases
(`src/types.rs`'s `primary_for_view`, `quorum_f`, `majority`, `ReplicaId`,
`ViewNumber`, `OpNumber`, `CommitNumber`). `Transport` was generalized from
`Transport<Op>` to `Transport<M>` so it presupposes neither message set.

## 1. Definition-by-definition mapping

| TLA+ | Rust | Notes |
|---|---|---|
| `Normal`, `ViewChange`, `StateTransfer` | `types::Status` | three variants |
| `LogEntryType` | `types::LogEntry<Op>` | one field |
| `AnyDest` | *no field*; `GetState` is broadcast | §2 |
| `Nil` | absent | only ever a broadcast `dest` placeholder |
| `messages` (bag) | `Transport` + `Replica::deferred` | §3 — retention is protocol-significant here |
| `ReceivableMsg` | `Replica::try_deliver` + `is_deferrable` | §3 |
| `rep_status` … `rep_last_normal_view` | `Replica` fields | 1:1 |
| `rep_sent_dvc`, `rep_sent_sv` | `sent_dvc`, `sent_sv` | note: no `rep_sent_svc` in this spec |
| `ResetSentVars` | inline in `enter_view_change` / `try_start_view` | |
| `IsNormalPrimary`, `IsNormalBackup` | `Replica::is_normal_primary` / `is_normal_backup` | |
| `Init` | `Replica::new` / `harness::Cluster::new` | |
| `ReceiveClientRequest` | `Replica::on_client_request` | §4 on the absent dedup |
| `ReceivePrepareMsg` | `Replica::try_prepare` (first branch) | |
| `SendGetState` | `Replica::try_prepare` (second branch) | §2, §3 |
| `ReceiveGetState` | `Replica::try_get_state` | |
| `ReceiveNewState` | `Replica::try_new_state` | |
| `ReceivePrepareOkMsg` | `Replica::try_prepare_ok` | `>` not `+1` |
| `IsCommitted` | `Replica::is_committed` | threshold is `f`, not `f+1`; see the doc comment for why that is a majority |
| `ExecuteOp` | `Replica::advance_commit` | drains to a fixed point |
| `TimerSendSVC` | `Replica::on_timer_start_view_change` | no `NotInPhaseSVC` guard |
| `ReceiveHigherSVC` / `ReceiveMatchingSVC` | `Replica::try_start_view_change` | one dispatch |
| `SendDVC` | `Replica::maybe_send_dvc` | quorum from `svc_received` |
| `ReceiveHigherDVC` / `ReceiveMatchingDVC` | `Replica::try_do_view_change` | one dispatch |
| `ValidDvc` | `Replica::valid_dvcs` | exact view match |
| `HighestLog` / `HighestOpNumber` / `HighestCommitNumber` | `Replica::compute_sv_state` | `max_by_key` instead of `CHOOSE`; total where `CHOOSE` is undefined without a unique maximum |
| `SendSV` | `Replica::maybe_send_sv` | view `UNCHANGED` |
| `ReceiveSV` | `Replica::try_start_view` | narrower equal-case guard |
| `NoLogDivergence` | `harness::no_log_divergence` | |
| `CommitNumberNeverHigherThanOpNumber` | `harness::commit_number_never_higher_than_op_number` | **new in this spec** |
| `AcknowledgedWritesExistOnMajority` | `harness::acknowledged_write_on_majority` | reshaped; `aux_client_acked` not modeled |
| `AcknowledgedWriteNotLost` | *not ported* | alternate form for a total-replica-loss scenario this spec does not model |
| `TestInv` | *not ported* | `== TRUE` in the spec |
| `no_progress`, `NoProgressChange`, `aux_svc`, `StartViewOnTimerLimit`, `symmValues`, `WFActions`, `Liveness`, `Spec`, `LivenessSpec` | *not ported* | checker scaffolding; `MAPPING.md` §5 |

## 2. `AnyDest`: the one place a real network forces a choice

`GetState` is the only message the spec does not address to a replica. It
sets `dest |-> AnyDest`, and `ReceivableMsg` lets any non-sender claim that
single bag entry. The spec states the purpose outright:

> The GetState message is sent to AnyDest which is a trick to avoid the need
> for resends (and thus much longer histories) when a subset of other
> replicas are unavailable.

So `AnyDest` is a device for shrinking TLC's state space, standing in for
the resend loop a real implementation would otherwise need. This port sends
the `GetState` to every peer — the mechanism `AnyDest` abbreviates, not a
workaround layered over it.

The extra replies broadcasting can produce are **provably inert**, which is
what makes this safe rather than merely convenient: `ReceiveNewState`
requires `rep_status[r] = StateTransfer`, and accepting the first reply sets
`rep_status` to `Normal` *and* raises `rep_view_number` to that reply's
`view_number`. Every sibling reply carries the same `view_number` (they all
answer the same `GetState`, and `ReceiveGetState` replies with
`view_number |-> View(r) = m.view_number`), so each then fails the strict
`m.view_number > View(r)` guard, permanently. They are discarded by
`prune_deferred`.

`SendOnce` (rather than `Send`) needs no counterpart: the spec says it is
"used to avoid the need for an extra variable used to disable the action
once the message is sent", and `SendGetState` already sets
`rep_status[r] = StateTransfer`, which falsifies its own `IsNormalBackup(r)`
guard.

**A defect in the spec, reproduced deliberately in only one direction:**
`GetStateMsgType` declares `[type, view_number, dest, source]` with no
`op_number`, yet `SendGetState` constructs the record with
`op_number |-> rep_commit_number[r]` and `ReceiveGetState` reads
`m.op_number` in both its guard and its reply. The `*MsgType` definitions
are unused documentation in this spec (nothing constrains messages to them),
so the actions are authoritative and `GetStateMsg` carries `op_number`.
Omitting it would make `ReceiveGetState` unimplementable.

## 3. Message retention: the structural obligation state transfer adds

This is the most consequential difference between the two ports, and the
one place where `src/replica.rs`'s approach would have been *wrong* here.

In TLA+, `messages` maps a message to a pending delivery count. Receive
actions normally call `Discard`, decrementing it. But when **no** guard is
satisfied, nothing fires and the message stays at count 1, eligible forever
— so if local state later changes to satisfy a guard, that same message is
delivered then.

`VR_INC_RESEND.tla` needs the same machinery — `vsr-view-change`'s
`Replica::deferred` retains `Prepare` and `PrepareOk` for exactly this
reason, since that spec's strict-successor guards hold an overtaking
message rather than accepting it. What is new *here* is `SendGetState`,
the only receive action in either spec that fires *without* discarding its
trigger — its `UNCHANGED` list
omits `messages`, and it calls `SendOnce` rather than `DiscardAndSend`. The
triggering `Prepare` stays in the bag precisely so that, once
`ReceiveNewState` closes the gap, that same `Prepare` is delivered again and
satisfies `ReceivePrepareMsg`. Without retention, the operation that
motivated the transfer is simply lost.

`Replica::deferred` models this. Deferring *everything* would be unfaithful
in the other direction and unbounded, so each message type was analyzed
against the fact that **`rep_view_number[r]` never decreases** (every action
assigning it sets `View(r)+1` or some `m.view_number > View(r)`):

- **Deferred** — `Prepare` (an op gap closes as `rep_op_number[r]` grows;
  a higher view is the `SendGetState` path), `GetState` (a replica in
  `ViewChange` at view `V` can return to `Normal` *at the same `V`*, since
  `SendSV` leaves `rep_view_number` `UNCHANGED`), `NewState` (a replica can
  enter `StateTransfer` later while still below `m.view_number`).
- **Dropped, with proof** — `PrepareOk`, `StartViewChange`, `DoViewChange`,
  `StartView`. Each proof is written out in
  `src/replica.rs`'s module doc. The shared shape: the
  "higher view" cases fire immediately (neither `ReceiveHigherSVC`,
  `ReceiveHigherDVC` nor `ReceiveSV`'s `>` disjunct has a status guard), and
  the "equal view" cases require `ViewChange` at a view the replica can only
  leave upward, so a view once passed in `Normal` can never become matchable
  again.

`prune_deferred` drops entries the moment monotonicity makes them dead,
which bounds the buffer without imposing policy the spec lacks.
`retry_deferred` re-offers the rest to a fixed point; its termination
argument is in the method's doc comment. A production deployment would also
want a hard cap — that is left to the caller rather than invented here,
since the spec's bag is unbounded.

## 4. Deliberate non-additions

`src/replica.rs` added a best-effort `(client_id, request_number)`
de-duplication map, flagged there as outside its spec. **That is not
repeated here.** This spec's `LogEntryType == [operation: Values]` has no
field to key on, so adding one would mean inventing state the messages
cannot carry. The spec's own guard `v \notin DOMAIN aux_client_acked` is a
state-space limiter (its comment: "required for invariants"), not a protocol
rule. Idempotent client requests must be handled above this port, exactly as
the spec defers them to the client table it excludes.

Likewise not added: buffering of out-of-order `Prepare`s beyond what the
bag-retention model above provides; any handling of `ReceiveGetState`'s
acknowledged gap (the spec notes "an implementation would need to take into
account the situation where the message op-number is lower than its own" —
that case is left unimplemented rather than guessed at); and iterative
catch-up when one `NewState` does not fully close a gap.

## 5. One invariant dropped, one gained

`NoReplicaMoreThanOneViewAheadOfMajority` from `VR_INC_RESEND.tla` is
**absent from this spec**, and is not ported. That is not an oversight in
either direction: it is a property *of increment mode*. Under jump mode a
replica adopts `m.view_number` wholesale and can legitimately land many
views ahead of a majority, so the predicate is false by construction here.

`CommitNumberNeverHigherThanOpNumber` is new, and is the invariant most
exposed by state transfer, since `ReceiveNewState` assigns `rep_op_number`
and `rep_commit_number` together from a peer's values. It is checked by
`Cluster::check_invariants` after every step in
`tests/state_transfer_test.rs`.
