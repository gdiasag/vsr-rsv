//! Rust port of the `VR_STATE_TRANSFER` TLA+ specification of Viewstamped
//! Replication Revisited: normal operations, view changes (jump-mode view
//! numbers), and the state transfer sub-protocol.
//!
//! # Its sibling crate
//!
//! This is a **sibling** of `vsr-view-change`, the port of
//! `VR_INC_RESEND.tla`, not a layer on top of it. The two specs disagree on
//! view-change mode, SVC resend, DVC bookkeeping, log entry shape, and
//! several individual action guards; [`types`] tabulates every difference.
//! Mixing them would mean inventing behavior neither spec defines, so the
//! two are independent crates that share no code — even the definitions
//! that are byte-for-byte identical in both spec files (`Primary(v)`, the
//! quorum arithmetic, the [`Transport`] abstraction) are duplicated rather
//! than shared.
//!
//! Entry point: [`replica::Replica`]. Cluster-level invariants live in
//! [`harness`], since they quantify over all replicas at once.
//!
//! See `MAPPING.md` at the crate root for the definition-by-definition
//! mapping, the retention analysis behind `SendGetState`, and the list of
//! constructs with no runtime counterpart.

pub mod harness;
pub mod message;
pub mod replica;
pub mod transport;
pub mod types;

pub use message::Message;
pub use replica::{Committed, Replica};
pub use transport::Transport;
pub use types::{CommitNumber, LogEntry, OpNumber, ReplicaId, Status, ViewNumber};
