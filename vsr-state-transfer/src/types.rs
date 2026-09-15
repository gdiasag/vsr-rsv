//! Types for `VR_STATE_TRANSFER.tla`.
//!
//! # This is a sibling port, not an extension of `vsr-view-change`
//!
//! `VR_STATE_TRANSFER.tla` is a **different specification module** from
//! `VR_INC_RESEND.tla`, not a superset of it. Bolting `GetState`/`NewState`
//! onto the `vsr-view-change` crate's `Replica` would silently carry over
//! increment-mode view changes and SVC resend — behavior this spec does not
//! have — and would require inventing semantics for combinations neither
//! spec defines. That is precisely the ad hoc extrapolation to avoid, so
//! this is an independent, equally strict port in its own crate.
//!
//! The two specs differ in these places, every one of which changes code:
//!
//! | | `VR_INC_RESEND.tla` (`vsr-view-change`) | `VR_STATE_TRANSFER.tla` (here) |
//! |---|---|---|
//! | Adopting a higher view | **increment**: always `View(r)+1` | **jump**: `m.view_number` verbatim |
//! | SVC resend | `rep_sent_svc` + `ResendSVC` action | **absent**; `TimerSendSVC` may instead fire at any time ("NEWVIEWCHANGE mode") |
//! | `TimerSendSVC` guard | `~IsPrimary(r) /\ NotInPhaseSVC(r)` | `~IsNormalPrimary(r)` only |
//! | DVC bookkeeping | explicit `rep_recv_dvc` variable | **none**; derived by querying the message bag |
//! | `ValidDvc` | `m.view_number >= View(r)` | `m.view_number = View(r)` (exact) |
//! | `SendSV` | recomputes view via `HighestViewNumber` | leaves `rep_view_number` `UNCHANGED` |
//! | `LogEntryType` | `[view_number, operation, client_id, request_number]` | **`[operation]` only** |
//! | `ReceivePrepareOkMsg` | `m.op_number = tracked + 1` | `m.op_number > tracked` |
//! | `ReceiveMatchingDVC` | no status guard | requires `status = ViewChange` |
//! | `ReceiveSV` | `m.view_number >= View(r)` | `(= /\ ViewChange) \/ >` |
//! | Statuses | `{Normal, ViewChange}` | `{Normal, ViewChange, StateTransfer}` |
//!
//! Each difference is restated at its point of use in
//! [`crate::replica`], and consolidated in `MAPPING.md`.
//!
//! The only definitions common to both ports are **byte-for-byte identical
//! in both spec files** and carry no protocol behavior of their own:
//! `Primary(v) == 1 + ((v-1) % ReplicaCount)` and the `ReplicaCount \div 2`
//! quorum arithmetic ([`primary_for_view`], [`quorum_f`], [`majority`]),
//! plus the numeric id aliases. They are **duplicated below rather than
//! shared**, so this crate depends on nothing and no behavior can be
//! inherited from the other port by accident.
//!
//! TLA+ uses unbounded `Nat` for the counters purely because the model
//! checker only ever explores small finite prefixes of them. In an
//! implementation they are unbounded-in-principle but bounded-in-practice
//! counters, so `u64` is the faithful, practically-safe choice.

use std::fmt;

/// A replica's identity. In the spec, `replicas == 1..ReplicaCount`; the
/// same "small dense integer" shape is kept rather than e.g. a `Uuid`,
/// because `Primary(v) == 1 + ((v-1) % ReplicaCount)` relies on replica ids
/// being a contiguous range starting at 1.
pub type ReplicaId = u32;

/// `rep_view_number[r]` in the spec.
pub type ViewNumber = u64;

/// `rep_op_number[r]` in the spec.
pub type OpNumber = u64;

/// `rep_commit_number[r]` in the spec.
pub type CommitNumber = u64;

/// `Primary(v) == 1 + ((v-1) % ReplicaCount)`.
///
/// Requires `replica_count > 0`; panics otherwise (the spec's
/// `ReplicaCount` is an implicitly-positive model constant, so this mirrors
/// that assumption rather than silently returning nonsense).
pub fn primary_for_view(view_number: ViewNumber, replica_count: u32) -> ReplicaId {
    assert!(replica_count > 0, "replica_count must be > 0");
    let rc = replica_count as u64;
    (1 + ((view_number.saturating_sub(1)) % rc)) as ReplicaId
}

/// `f == ReplicaCount \div 2`, the maximum number of tolerated failures and
/// the threshold `SendDVC` and `IsCommitted` compare against.
pub fn quorum_f(replica_count: u32) -> u32 {
    replica_count / 2
}

/// `(ReplicaCount \div 2) + 1`, the majority quorum size used by `SendSV`'s
/// DVC-quorum check.
pub fn majority(replica_count: u32) -> u32 {
    quorum_f(replica_count) + 1
}

/// `rep_status[r] \in {Normal, ViewChange, StateTransfer}`.
///
/// A distinct type from `vsr-view-change`'s `Status`, which has only two
/// variants — not an extension of it, because the specs' status sets are
/// genuinely different and conflating them would let a
/// `VR_INC_RESEND`-shaped value flow into code that must handle
/// `StateTransfer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Normal,
    ViewChange,
    StateTransfer,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Status::Normal => write!(f, "Normal"),
            Status::ViewChange => write!(f, "ViewChange"),
            Status::StateTransfer => write!(f, "StateTransfer"),
        }
    }
}

/// `LogEntryType == [operation: Values]`.
///
/// One field. Deliberately **not** reusing `vsr-view-change`'s four-field
/// `LogEntry`: this spec's log entries carry no `view_number`,
/// `client_id`, or `request_number`. Nothing is added back — notably no
/// client-request de-duplication key, since this spec's messages
/// structurally cannot carry one (see
/// [`crate::replica::Replica::on_client_request`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry<Op> {
    pub operation: Op,
}
