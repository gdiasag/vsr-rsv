//! A multi-replica simulation harness plus runtime checks for the spec's
//! safety invariants (`NoLogDivergence`, `AcknowledgedWritesExistOnMajority`,
//! `NoReplicaMoreThanOneViewAheadOfMajority`, `ReceivedDVCsAllSameView`).
//!
//! ## Why this exists, and its limits
//!
//! [`crate::replica::Replica`] deliberately only knows about itself — real
//! deployments run each replica as a separate process/node with no shared
//! memory, so there is no single Rust value that could hold "the system's
//! global state" the way the spec's `rep_status : replicas -> ...` etc. do.
//! That means the spec's `INV`s, which are predicates over *all* replicas
//! at once, have no home in the core library — they are properties of an
//! entire running cluster, not of any one node.
//!
//! This module fills that gap for *testing purposes only*: it drives
//! several [`Replica`] values together in one process, with a controllable
//! (lossy/reordering) in-memory transport, and exposes the same invariants
//! as ordinary functions the test suite can assert after every step. This
//! is example-based / property-based testing of specific executions, which
//! is fundamentally weaker than what TLC does for the spec — TLC
//! *exhaustively* explores the full reachable state space (up to the model
//! bounds) and *proves* an invariant holds on every reachable state, or
//! produces a minimal counterexample; a Rust test only checks invariants
//! on the particular executions it happens to generate. If bit-for-bit
//! parity with TLC's guarantees is wanted, the right tool is a Rust model
//! checker such as [`stateright`](https://docs.rs/stateright) (an
//! explicit-state model checker in the same spirit as TLC), reusing this
//! harness's `Cluster` as its `Model::State`; that port is future work
//! and intentionally not attempted here (see `MAPPING.md`).
//!
//! `no_progress` / `NoProgressChange` (the spec's liveness-testing control
//! variable) has no equivalent here either: it exists purely to let TLC
//! explore "a minority of replicas stop participating" while still using
//! weak fairness for a liveness proof. This harness only checks safety
//! invariants, not liveness, so nothing plays that role — a real
//! integration test for liveness would instead drive real timers and
//! observe wall-clock convergence, which is a very different exercise.

use std::collections::BTreeMap;

use crate::message::Message;
use crate::replica::Replica;
use crate::transport::Transport;
use crate::types::{OpNumber, ReplicaId, Status};

/// A pending, not-yet-delivered message in the simulated network.
struct Envelope<Op> {
    to: ReplicaId,
    msg: Message<Op>,
}

/// An in-memory transport shared by every [`Replica`] in a [`Cluster`]: all
/// sends land in one FIFO-per-cluster queue that [`Cluster::step`] drains.
/// This is one concrete delivery policy plugged into the [`Transport`]
/// trait (see `transport.rs` for why the trait itself stays delivery-policy
/// agnostic); it delivers everything, in send order, exactly once — i.e.
/// the "no loss, no duplication, no reordering" corner of what the spec's
/// bag allows. Loss/duplication/reordering can be layered on top by a test
/// choosing not to call `step` for some envelopes, or by cloning one before
/// delivering it twice.
struct QueueTransport<Op> {
    queue: Vec<Envelope<Op>>,
}

impl<Op> Transport<Message<Op>> for QueueTransport<Op> {
    fn send(&mut self, to: ReplicaId, msg: Message<Op>) {
        self.queue.push(Envelope { to, msg });
    }
}

/// Several replicas plus the messages currently in flight between them.
/// Corresponds to the projection of TLA+'s global state
/// (`<<rep_status, rep_log, ..., messages>>`) that a test needs to drive
/// and inspect a whole run.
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
    /// `Init`, for `replica_count` replicas with ids `1..=replica_count`.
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
    /// may still send; nothing reaches them). This is the harness analogue
    /// of the scenario `no_progress` sets up for TLC: a minority that
    /// cannot participate in a view change.
    pub fn partition(&mut self, ids: &[ReplicaId]) {
        self.partitioned = ids.to_vec();
    }

    pub fn heal(&mut self) {
        self.partitioned.clear();
    }

    /// Delivers every currently-queued message to its destination,
    /// possibly enqueuing further messages as a result (e.g. a `Prepare`
    /// delivery enqueues a `PrepareOk`), and repeats until quiescent. This
    /// is the harness's way of letting a test say "let the system settle"
    /// without hand-driving every single spec action itself.
    pub fn drain(&mut self) {
        loop {
            let pending = std::mem::take(&mut self.transport.queue);
            if pending.is_empty() {
                break;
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

    /// Gives every primary a chance to commit whatever it can. Corresponds
    /// to firing `ExecuteOp` to a fixed point across all replicas.
    pub fn advance_all_commits(&mut self) {
        for r in self.replicas.values_mut() {
            let _ = r.advance_commit();
        }
    }

    pub fn transport_mut(&mut self) -> &mut impl Transport<Message<Op>> {
        &mut self.transport
    }

    /// Convenience wrapper around [`Replica::on_client_request`] that
    /// borrows `replicas` and `transport` as the two disjoint fields they
    /// are, avoiding the double-mutable-borrow a caller would otherwise
    /// hit trying to call `cluster.replicas.get_mut(..)` and
    /// `cluster.transport_mut()` in the same expression.
    pub fn client_request(
        &mut self,
        id: ReplicaId,
        client_id: crate::types::ClientId,
        request_number: crate::types::RequestNumber,
        op: Op,
    ) -> bool {
        let Cluster {
            replicas,
            transport,
            ..
        } = self;
        match replicas.get_mut(&id) {
            Some(r) => r.on_client_request(transport, client_id, request_number, op),
            None => false,
        }
    }

    /// Convenience wrapper around [`Replica::on_timer_start_view_change`].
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
}

// ------------------------------------------------------------------
// Invariants
// ------------------------------------------------------------------
//
// These take the replica map rather than a [`Cluster`], so that any driver
// can use them — the spec's `INV`s are properties of a set of replicas, not
// of this module's particular test harness. `vsr-schedule`'s adversarial
// scheduler keeps its own world and checks the same predicates.

/// Every replica, keyed by id: what a [`Cluster`] holds, and the only thing
/// the invariants below need.
pub type Replicas<Op> = BTreeMap<ReplicaId, Replica<Op>>;

/// `NoLogDivergence`: no two replicas ever committed conflicting entries
/// at the same op number.
pub fn no_log_divergence<Op: PartialEq>(replicas: &Replicas<Op>) -> Result<(), String> {
    let reps: Vec<&Replica<Op>> = replicas.values().collect();
    for i in 0..reps.len() {
        for j in (i + 1)..reps.len() {
            let (r1, r2) = (reps[i], reps[j]);
            let max_common = r1.commit_number.min(r2.commit_number);
            for op_number in 1..=max_common {
                let idx = (op_number - 1) as usize;
                if idx < r1.log.len() && idx < r2.log.len() && r1.log[idx] != r2.log[idx] {
                    return Err(format!(
                        "log divergence at op {op_number} between replica {} and {}",
                        r1.id, r2.id
                    ));
                }
            }
        }
    }
    Ok(())
}

/// `NoReplicaMoreThanOneViewAheadOfMajority`.
pub fn no_replica_more_than_one_view_ahead_of_majority<Op>(
    replicas: &Replicas<Op>,
) -> Result<(), String> {
    let n = replicas.len() as u32;
    let majority = crate::types::majority(n);
    for r in replicas.values() {
        let behind: Vec<ReplicaId> = replicas
            .values()
            .filter(|other| other.id != r.id && other.view_number < r.view_number.saturating_sub(1))
            .map(|other| other.id)
            .collect();
        if behind.len() as u32 >= majority {
            return Err(format!(
                "replica {} is more than one view ahead of a majority ({:?} lag behind)",
                r.id, behind
            ));
        }
    }
    Ok(())
}

/// `ReceivedDVCsAllSameView`. The spec's own comment: "This can be
/// violated, disable unless you want to see a counterexample" — kept here
/// as an opt-in check (not run by default in the test suite) for the same
/// reason.
pub fn received_dvcs_all_same_view<Op>(replicas: &Replicas<Op>) -> Result<(), String> {
    for r in replicas.values() {
        if r.status != Status::ViewChange {
            continue;
        }
        let views: std::collections::HashSet<_> =
            r.recv_dvc.values().map(|m| m.view_number).collect();
        if views.len() > 1 {
            return Err(format!(
                "replica {} holds DVCs from more than one view: {views:?}",
                r.id
            ));
        }
    }
    Ok(())
}

/// A minimal analogue of `AcknowledgedWritesExistOnMajority` for tests that
/// track commit acknowledgement themselves (the spec's `aux_client_acked`
/// is a state-space-limiting auxiliary variable, not modeled in the core
/// library — see `replica.rs`'s `Committed<Op>` doc comment). Given an op
/// number known to have been acknowledged as committed, checks that a
/// majority of replicas have it in their log.
pub fn acknowledged_write_on_majority<Op>(
    replicas: &Replicas<Op>,
    op_number: OpNumber,
) -> Result<(), String> {
    let n = replicas.len() as u32;
    let majority = crate::types::majority(n);
    let have_it = replicas
        .values()
        .filter(|r| (op_number as usize) <= r.log.len())
        .count() as u32;
    if have_it < majority {
        return Err(format!(
            "acknowledged op {op_number} exists on only {have_it}/{n} replicas, need {majority}"
        ));
    }
    Ok(())
}
