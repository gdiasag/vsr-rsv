//! Message delivery abstraction.
//!
//! ## Mapping from TLA+
//!
//! The spec's `Send`, `SendOnce`, `Broadcast`, `Discard`, `DiscardAndSend`,
//! `DiscardAndBroadcast` all mutate one global variable, `messages : Message
//! -> Nat`, a "how many pending copies of this exact message still need to
//! be delivered" map. Two properties of that model have no direct
//! implementation analogue and are handled differently here:
//!
//! 1. **Nondeterministic, checker-controlled delivery.** In TLA+, a message
//!    with a positive count is only a *candidate* for delivery — whether
//!    and when `ReceivePrepareMsg` etc. actually fires for it is up to the
//!    model checker's exploration (this is what makes loss, reordering, and
//!    duplication "free" in the model). A real [`Transport`] implementation
//!    must *actually* decide this: an in-process channel might deliver
//!    everything in order; a UDP-backed one might drop, duplicate, or
//!    reorder for real. `Transport` is intentionally just a `send`
//!    primitive so that any of these delivery policies can be plugged in
//!    underneath it, and [`crate::harness`] provides one such policy: a
//!    FIFO in-memory queue with per-replica partitioning, which covers
//!    loss but not yet reordering or duplication. The retention half of
//!    the bag's semantics — a message no action is enabled for staying
//!    available — lives in [`crate::replica::Replica`], not here, so that
//!    a reordering transport can be dropped in without the replica losing
//!    messages the spec would have delivered.
//! 2. **Discard.** TLA+ actions explicitly `Discard` the message they
//!    consumed, since the bag is shared global state other actions can
//!    also see. A [`Transport`]-based receiver has no such shared bag to
//!    clean up — "discarding" is simply not calling `send` again with that
//!    message, i.e. it is the *absence* of an effect, not a step that needs
//!    its own method.

use crate::types::ReplicaId;

/// Sends a message to exactly one destination replica.
///
/// Generic over the message type `M` rather than fixed to
/// [`crate::message::Message`]: the two ports (`vsr-view-change` and
/// `vsr-state-transfer`) carry the same delivery abstraction over different
/// message sets, and keeping it generic is what lets each crate hold its
/// own copy without the trait presupposing either spec's messages.
///
/// This corresponds to the "one candidate copy of a message aimed at one
/// `dest`" that the spec's bag entries represent. Broadcasting (`Broadcast`
/// in the spec) is implemented in [`crate::replica::Replica`] as a loop
/// over peers calling `send` once per peer — there is no separate
/// broadcast primitive here because, unlike the spec's bag (which records a
/// broadcast as one update touching many keys at once), a real transport
/// has no atomic multi-destination primitive to model faithfully; modeling
/// it as N independent sends is in fact *more* faithful to how a real
/// network behaves (each copy can independently be lost/delayed).
pub trait Transport<M> {
    fn send(&mut self, to: ReplicaId, msg: M);
}

/// A [`Transport`] that simply records every send, for use in unit tests
/// that only care about *what* a replica tried to send, not delivering it
/// anywhere.
#[derive(Default)]
pub struct RecordingTransport<M> {
    pub sent: Vec<(ReplicaId, M)>,
}

impl<M> RecordingTransport<M> {
    pub fn new() -> Self {
        Self { sent: Vec::new() }
    }
}

impl<M> Transport<M> for RecordingTransport<M> {
    fn send(&mut self, to: ReplicaId, msg: M) {
        self.sent.push((to, msg));
    }
}
