//! Core identifiers and value types.
//!
//! ## Mapping from TLA+
//!
//! | TLA+                     | Rust                          |
//! |---------------------------|-------------------------------|
//! | `replicas` (`1..ReplicaCount`, a set of ints) | [`ReplicaId`] (`u32`) + `Vec<ReplicaId>` |
//! | `rep_view_number[r]`      | [`ViewNumber`] (`u64`)        |
//! | `rep_op_number[r]`        | [`OpNumber`] (`u64`)          |
//! | `rep_commit_number[r]`    | [`CommitNumber`] (`u64`)      |
//! | `LogEntryType`            | [`LogEntry<Op>`]              |
//! | `Normal` / `ViewChange`   | [`Status`]                    |
//!
//! TLA+ uses unbounded `Nat` for these counters purely because the model
//! checker only ever explores small finite prefixes of them. In an
//! implementation they are unbounded-in-principle but bounded-in-practice
//! counters, so `u64` (rather than TLA+'s mathematical naturals) is the
//! faithful, practically-safe choice.

use std::fmt;

/// A replica's identity. In the spec, `replicas == 1..ReplicaCount`; we keep
/// the same "small dense integer" shape rather than e.g. a `Uuid`, because
/// the spec's `Primary(v) == 1 + ((v-1) % ReplicaCount)` computation relies
/// on replica ids being a contiguous range starting at 1.
pub type ReplicaId = u32;

/// `rep_view_number[r]` in the spec.
pub type ViewNumber = u64;

/// `rep_op_number[r]` in the spec.
pub type OpNumber = u64;

/// `rep_commit_number[r]` in the spec.
pub type CommitNumber = u64;

/// Identifies the client that issued a request. The spec's `LogEntryType`
/// declares this field but the spec's client table is explicitly out of
/// scope ("does not include: client table related stuff"), so
/// `ReceiveClientRequest` always sets it to `Nil`. We keep a real field
/// because a usable implementation needs it for request de-duplication,
/// even though that de-duplication logic itself has no TLA+ counterpart
/// here (see `MAPPING.md`, "Client table").
pub type ClientId = u64;

/// `request_number` in `LogEntryType`. Same status as `ClientId` above:
/// declared in the spec's type but never populated by any spec action.
pub type RequestNumber = u64;

/// Mirrors `rep_status[r] \in {Normal, ViewChange}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Normal,
    ViewChange,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Status::Normal => write!(f, "Normal"),
            Status::ViewChange => write!(f, "ViewChange"),
        }
    }
}

/// Mirrors the spec's `LogEntryType`:
/// ```tla
/// LogEntryType ==
///     [view_number: Nat,
///      operation: Values,
///      client_id: Nat,
///      request_number: Nat]
/// ```
/// `Op` stands in for the spec's `Values` constant set: the spec is
/// deliberately agnostic about what an operation *is* (it only needs
/// equality, for `NoLogDivergence`), so we generalize it to a type
/// parameter instead of hard-coding a value set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry<Op> {
    pub view_number: ViewNumber,
    pub operation: Op,
    pub client_id: ClientId,
    pub request_number: RequestNumber,
}

/// `Primary(v) == 1 + ((v-1) % ReplicaCount)`.
///
/// Requires `replica_count > 0`; panics otherwise (the spec's `ReplicaCount`
/// is an implicitly-positive model constant, so this mirrors that
/// assumption rather than silently returning nonsense).
pub fn primary_for_view(view_number: ViewNumber, replica_count: u32) -> ReplicaId {
    assert!(replica_count > 0, "replica_count must be > 0");
    let rc = replica_count as u64;
    (1 + ((view_number.saturating_sub(1)) % rc)) as ReplicaId
}

/// `Quantify(S, P) >= (ReplicaCount \div 2) + 1`, i.e. strict majority size.
/// `f = ReplicaCount \div 2` is the maximum number of tolerated failures.
pub fn quorum_f(replica_count: u32) -> u32 {
    replica_count / 2
}

/// `(ReplicaCount \div 2) + 1`, the majority quorum size used by
/// `IsCommitted`, `SendSV`'s DVC-quorum check, etc.
pub fn majority(replica_count: u32) -> u32 {
    quorum_f(replica_count) + 1
}
