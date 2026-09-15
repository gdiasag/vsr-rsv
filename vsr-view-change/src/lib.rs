//! Rust port of the `VR_INC_RESEND` TLA+ specification of Viewstamped
//! Replication Revisited: increment-mode view numbers, with
//! `StartViewChange` resend on a stalled view change.
//!
//! This crate is a *port of protocol logic*, not a transliteration of the
//! spec's model-checking machinery. The two have different jobs: the spec
//! exists to be exhaustively checked by TLC against a handful of safety and
//! liveness properties over a small bounded model; this crate exists to run
//! as one node in a real cluster. Every module doc comment below explains,
//! for its slice of the spec, what maps over directly, what had to change
//! shape, and — most importantly — what has *no* implementation equivalent
//! and why. See `MAPPING.md` at the crate root for the consolidated,
//! spec-wide version of that discussion.
//!
//! Start with [`replica::Replica`], the single-node state machine that
//! corresponds to the spec's per-`r` projection of every `rep_*` variable.
//!
//! # Its sibling crate
//!
//! `vsr-state-transfer` is a separate, equally strict port of
//! `VR_STATE_TRANSFER.tla`, which adds the state transfer sub-protocol but
//! also *differs* from `VR_INC_RESEND.tla` in view-change mode, SVC resend,
//! DVC bookkeeping, log entry shape, and several action guards. The two
//! are siblings rather than layers, which is why they are independent
//! crates that share no code: see that crate's `types` module doc for the
//! full comparison. The definitions that are byte-for-byte identical in
//! both spec files — `Primary(v)`, the quorum arithmetic, and the
//! [`Transport`] abstraction — are duplicated there rather than shared, so
//! that no behavior can cross between the two ports.

pub mod harness;
pub mod message;
pub mod replica;
pub mod transport;
pub mod types;

pub use message::Message;
pub use replica::{Committed, Replica};
pub use transport::Transport;
pub use types::{
    ClientId, CommitNumber, LogEntry, OpNumber, ReplicaId, RequestNumber, Status, ViewNumber,
};
