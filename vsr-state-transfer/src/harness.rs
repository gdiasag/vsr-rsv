//! Multi-replica test harness and the ported safety invariants for
//! `VR_STATE_TRANSFER.tla`.
//!
//! The invariants are predicates over *every* replica at once, so they have
//! no home on a single [`Replica`] — they are properties of a running
//! cluster. This module assembles one in-process for testing, exactly as
//! `vsr-view-change`'s harness does for the other spec; see that module's doc
//! for the full argument about why example-based testing here is strictly
//! weaker than TLC's exhaustive search, and why porting `Cluster` to a Rust
//! model checker (e.g. `stateright`) is the principled way to close that
//! gap.
//!
//! `no_progress` / `NoProgressChange` and the liveness properties
//! (`ConvergenceToView`, `OpEventuallyAllOrNothing`) are not modeled, for
//! the reasons set out in `MAPPING.md` §5 — they are proof scaffolding for
//! the checker, not protocol.

use std::collections::BTreeMap;

use crate::message::Message;
use crate::replica::Replica;
use crate::transport::Transport;
use crate::types::{majority, OpNumber, ReplicaId, Status};

struct Envelope<Op> {
    to: ReplicaId,
    msg: Message<Op>,
}

/// In-memory transport: every send lands in one FIFO queue that
/// [`Cluster::drain`] delivers. This is the "no loss, no duplication, no
/// reordering" corner of what the spec's bag permits — note that the bag's
/// own retention semantics (a message that satisfies no guard staying
/// available) are modeled inside [`Replica`], not here, so this transport
/// stays a pure delivery mechanism.
struct QueueTransport<Op> {
    queue: Vec<Envelope<Op>>,
}

impl<Op> Transport<Message<Op>> for QueueTransport<Op> {
    fn send(&mut self, to: ReplicaId, msg: Message<Op>) {
        self.queue.push(Envelope { to, msg });
    }
}

/// Several replicas plus the messages in flight between them.
pub struct Cluster<Op> {
    pub replicas: Replicas<Op>,
    transport: QueueTransport<Op>,
    /// Replicas that will not receive deliveries. Stands in for the
    /// *scenario* the spec's `no_progress` variable creates (a minority
    /// unable to participate), without reproducing `NoProgressChange` as a
    /// protocol action — here it is simply the harness declining to
    /// deliver, which is what an unreachable node looks like from outside.
    partitioned: Vec<ReplicaId>,
}

impl<Op: Clone> Cluster<Op> {
    /// `Init` for `replica_count` replicas with ids `1..=replica_count`.
    pub fn new(replica_count: u32) -> Self {
        let mut replicas = Replicas::new();
        for id in 1..=replica_count {
            let peers: Vec<ReplicaId> = (1..=replica_count).filter(|&p| p != id).collect();
            replicas.insert(id, Replica::new(id, replica_count, peers));
        }
        Cluster {
            replicas,
            transport: QueueTransport { queue: Vec::new() },
            partitioned: Vec::new(),
        }
    }

    /// Stops delivering to the given replicas (they keep their state and
    /// may still send; nothing reaches them).
    pub fn partition(&mut self, ids: &[ReplicaId]) {
        self.partitioned = ids.to_vec();
    }

    pub fn heal(&mut self) {
        self.partitioned.clear();
    }

    /// Delivers queued messages until quiescent. Messages addressed to a
    /// partitioned replica are discarded — equivalent to loss, which the
    /// spec's bag models by never firing a receive action for them.
    pub fn drain(&mut self) {
        loop {
            let pending = std::mem::take(&mut self.transport.queue);
            if pending.is_empty() {
                return;
            }
            for envelope in pending {
                if self.partitioned.contains(&envelope.to) {
                    continue;
                }
                if let Some(r) = self.replicas.get_mut(&envelope.to) {
                    r.handle_message(&mut self.transport, envelope.msg);
                }
            }
        }
    }

    /// Fires `ExecuteOp` to a fixed point on every replica.
    pub fn advance_all_commits(&mut self) {
        for r in self.replicas.values_mut() {
            let _ = r.advance_commit();
        }
    }

    /// `ReceiveClientRequest` at the named replica. Borrows `replicas` and
    /// `transport` as the disjoint fields they are.
    pub fn client_request(&mut self, id: ReplicaId, op: Op) -> bool {
        let Cluster {
            replicas,
            transport,
            ..
        } = self;
        match replicas.get_mut(&id) {
            Some(r) => r.on_client_request(transport, op),
            None => false,
        }
    }

    /// `TimerSendSVC` at the named replica.
    pub fn timer_start_view_change(&mut self, id: ReplicaId) -> bool {
        let Cluster {
            replicas,
            transport,
            ..
        } = self;
        match replicas.get_mut(&id) {
            Some(r) => r.on_timer_start_view_change(transport),
            None => false,
        }
    }

    /// Runs every safety invariant this spec declares. Call after each step
    /// of a scenario.
    pub fn check_invariants(&self) -> Result<(), String>
    where
        Op: PartialEq,
    {
        no_log_divergence(&self.replicas)?;
        commit_number_never_higher_than_op_number(&self.replicas)?;
        Ok(())
    }
}

// ----------------------------------------------------------------------
// Invariants
// ----------------------------------------------------------------------
//
// These take the replica map rather than a [`Cluster`], so that any driver
// can use them — the spec's `INV`s are properties of a set of replicas, not
// of this module's particular test harness.

/// Every replica, keyed by id: what a [`Cluster`] holds, and the only thing
/// the invariants below need.
pub type Replicas<Op> = BTreeMap<ReplicaId, Replica<Op>>;

/// `NoLogDivergence`: no two replicas hold different entries at an op
/// number both have committed.
///
/// This spec's version omits the `op_number \in DOMAIN rep_log[r]` guards
/// its `VR_INC_RESEND.tla` counterpart carries; those are redundant given
/// [`commit_number_never_higher_than_op_number`], and the bounds check here
/// is the Rust equivalent of the same reasoning.
pub fn no_log_divergence<Op: PartialEq>(replicas: &Replicas<Op>) -> Result<(), String> {
    let reps: Vec<&Replica<Op>> = replicas.values().collect();
    for i in 0..reps.len() {
        for j in (i + 1)..reps.len() {
            let (r1, r2) = (reps[i], reps[j]);
            let common = r1.commit_number.min(r2.commit_number);
            for op_number in 1..=common {
                let idx = (op_number - 1) as usize;
                if idx < r1.log.len() && idx < r2.log.len() && r1.log[idx] != r2.log[idx] {
                    return Err(format!(
                        "log divergence at op {op_number} between replicas {} and {}",
                        r1.id, r2.id
                    ));
                }
            }
        }
    }
    Ok(())
}

/// `CommitNumberNeverHigherThanOpNumber`.
///
/// New in this spec. Its comment explains the reasoning: because
/// replication is a simple broadcast that does not track each backup's log
/// end (unlike Raft's `nextIndex`/`matchIndex`), a replica must never learn
/// of a commit beyond the ops it actually holds. This is the invariant most
/// directly at risk from state transfer, since `ReceiveNewState` writes
/// `rep_op_number` and `rep_commit_number` together from a peer's values.
pub fn commit_number_never_higher_than_op_number<Op>(
    replicas: &Replicas<Op>,
) -> Result<(), String> {
    for r in replicas.values() {
        if r.commit_number > r.op_number {
            return Err(format!(
                "replica {} has commit_number {} > op_number {}",
                r.id, r.commit_number, r.op_number
            ));
        }
    }
    Ok(())
}

/// `AcknowledgedWritesExistOnMajority`, reshaped to take an explicit op
/// number: the spec tracks acknowledgement in `aux_client_acked`, an
/// auxiliary variable that exists for the checker and is not modeled here
/// (see [`crate::replica::Committed`]). Callers pass an op
/// number they observed commit.
pub fn acknowledged_write_on_majority<Op>(
    replicas: &Replicas<Op>,
    op_number: OpNumber,
) -> Result<(), String> {
    let n = replicas.len() as u32;
    let needed = majority(n);
    let have = replicas
        .values()
        .filter(|r| (op_number as usize) <= r.log.len())
        .count() as u32;
    if have < needed {
        return Err(format!(
            "acknowledged op {op_number} present on {have}/{n} replicas, need {needed}"
        ));
    }
    Ok(())
}

/// Convenience predicate for scenario assertions: is this replica mid
/// state transfer?
pub fn in_state_transfer<Op>(cluster: &Cluster<Op>, id: ReplicaId) -> bool {
    cluster
        .replicas
        .get(&id)
        .map(|r| r.status == Status::StateTransfer)
        .unwrap_or(false)
}
