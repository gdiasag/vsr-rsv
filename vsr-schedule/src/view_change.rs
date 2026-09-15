//! The strategy applied to `vsr-view-change`.
//!
//! # Shape of a run
//!
//! A run is a seed. From it the generator builds a [`Schedule`] in two
//! phases:
//!
//! 1. **Chaos.** Messages may be reordered, dropped or duplicated; timers
//!    fire at arbitrary moments; client requests arrive at arbitrary
//!    replicas. This is where bugs surface.
//! 2. **Heal.** No more loss, no more timers. Everything still pending is
//!    delivered until the cluster goes quiet.
//!
//! The split exists so that the second oracle below is a fair thing to
//! demand. A cluster whose last three `StartViewChange`s were dropped has
//! every right not to have converged; one that has been left alone with a
//! full network does not.
//!
//! # Two oracles, and why the second is not optional
//!
//! **After every step**, the invariants the specification declares —
//! reused from [`vsr_view_change::harness`] rather than reimplemented,
//! since those are already the ported versions — plus the structural facts
//! the spec implies but never states as an `INV`: `log.len() ==
//! op_number`, and `commit_number <= op_number`.
//!
//! **At quiescence**, convergence: every replica `Normal`, at one view,
//! with no divergence in the committed prefix.
//!
//! The second is what makes this a fair competitor. The SVC-credit bug
//! (`ReceiveHigherSVC` failing to credit its triggering message toward the
//! DVC quorum) violates **no safety invariant** — the cluster simply stops
//! electing a primary. `vsr-replay` catches it because its oracle is "the
//! spec fires `SendDVC` here and the implementation refuses", which the
//! invariants cannot express. Without a convergence check the comparison
//! would be rigged, and the finding that the two approaches need
//! *different oracles* is itself worth reporting.
//!
//! # `ReceiveClientRequest`'s dedup guard
//!
//! The port de-duplicates on `(client_id, request_number)`, which the spec
//! has no counterpart for — it limits the state space on the value
//! instead. The scheduler hands each request a strictly increasing request
//! number so that guard never fires, keeping the run about the ported
//! protocol rather than about an addition to it.

use std::collections::BTreeMap;
use std::fmt;

use vsr_view_change::harness::{
    acknowledged_write_on_majority, no_log_divergence,
    no_replica_more_than_one_view_ahead_of_majority, Replicas,
};
use vsr_view_change::message::Message;
use vsr_view_change::transport::RecordingTransport;
use vsr_view_change::types::{OpNumber, ReplicaId, Status};
use vsr_view_change::Replica;

use crate::rng::Rng;

/// The operation type: a plain label, as the spec's `Values` is a set of
/// uninterpreted model values.
pub type Op = String;

/// One thing the scheduler does to the cluster.
///
/// Steps are **self-describing** — "the nth message pending for replica r"
/// rather than "message 17 of the global queue" — so that deleting one
/// leaves the rest meaningful. That is what makes [`crate::shrink`] work:
/// a step that no longer finds its target is a no-op, not a
/// mis-interpretation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Hand the message to the replica and remove it from the network.
    /// Uses `step_deliver`, so a message the replica cannot yet use lands
    /// in the replica's *own* retention buffer.
    Deliver {
        to: ReplicaId,
        nth: usize,
    },
    /// Deliver without removing: the network duplicated it.
    Duplicate {
        to: ReplicaId,
        nth: usize,
    },
    /// Withhold the message for the rest of the chaos phase. It comes
    /// back when the network heals — see [`World::heal`] for why that is
    /// the honest model of what the specification means by loss.
    Drop {
        to: ReplicaId,
        nth: usize,
    },
    Timer(ReplicaId),
    ClientRequest(ReplicaId),
    Commit(ReplicaId),
    SendDvc(ReplicaId),
    SendSv(ReplicaId),
    RetryDeferred(ReplicaId),
    PollResendSvc(ReplicaId),
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::Deliver { to, nth } => write!(f, "deliver  r{to}[{nth}]"),
            Step::Duplicate { to, nth } => write!(f, "dup      r{to}[{nth}]"),
            Step::Drop { to, nth } => write!(f, "drop     r{to}[{nth}]"),
            Step::Timer(r) => write!(f, "timer    r{r}"),
            Step::ClientRequest(r) => write!(f, "request  r{r}"),
            Step::Commit(r) => write!(f, "commit   r{r}"),
            Step::SendDvc(r) => write!(f, "sendDVC  r{r}"),
            Step::SendSv(r) => write!(f, "sendSV   r{r}"),
            Step::RetryDeferred(r) => write!(f, "retry    r{r}"),
            Step::PollResendSvc(r) => write!(f, "resend   r{r}"),
        }
    }
}

/// A whole run: the chaos steps, then the healed tail.
pub type Schedule = Vec<Step>;

/// The cluster plus the network the scheduler controls.
pub struct World {
    pub replicas: Replicas<Op>,
    /// Messages in flight, in the order they were sent. The scheduler
    /// picks out of this by destination, which is where reordering comes
    /// from.
    pending: Vec<(ReplicaId, Message<Op>)>,
    /// Messages the chaos phase withheld, restored on [`World::heal`].
    withheld: Vec<(ReplicaId, Message<Op>)>,
    /// Replicas that take no part in this run: they receive nothing and do
    /// nothing. This is the spec's `no_progress`, and the liveness oracles
    /// excuse them exactly as `AllReplicasMoveToSameView` and
    /// `PausedOrHasOp` do.
    ///
    /// It is not a nicety. Sustained absence is a different thing from
    /// reordering, and some bugs need it: a replica that joins a view
    /// change by `ReceiveHigherSVC` will, in a fully-connected cluster of
    /// three, always receive a *matching* SVC from the third replica
    /// afterwards — so a bug in crediting the first one is masked, and no
    /// amount of shuffling a healthy network reveals it. Only a run where
    /// one replica never participates can.
    paused: Vec<ReplicaId>,
    replica_count: u32,
    next_request: u64,
    /// What the primary reported as committed, as `(op number, value)`.
    /// Stands in for the spec's `aux_client_acked`, which is checker
    /// bookkeeping the ports deliberately do not carry; both
    /// `AcknowledgedWritesExistOnMajority` and `OpEventuallyAllOrNothing`
    /// are stated over it, so the scheduler has to track it to check
    /// either.
    acknowledged: Vec<(OpNumber, Op)>,
}

impl World {
    pub fn new(replica_count: u32) -> World {
        let mut replicas = Replicas::new();
        for id in 1..=replica_count {
            let peers: Vec<ReplicaId> = (1..=replica_count).filter(|&p| p != id).collect();
            replicas.insert(id, Replica::new(id, replica_count, peers));
        }
        World {
            replicas,
            pending: Vec::new(),
            withheld: Vec::new(),
            paused: Vec::new(),
            replica_count,
            next_request: 1,
            acknowledged: Vec::new(),
        }
    }

    fn ids(&self) -> Vec<ReplicaId> {
        (1..=self.replica_count).collect()
    }

    /// Replicas that can act. The spec's `CanProgress(r)`.
    fn active(&self) -> Vec<ReplicaId> {
        self.ids()
            .into_iter()
            .filter(|id| !self.paused.contains(id))
            .collect()
    }

    /// Pauses a minority, as `NoProgressChange` does
    /// (`Cardinality(reps) <= ReplicaCount \div 2`). Panics on a majority,
    /// since no liveness property is claimed there and a run that asked
    /// for one would be meaningless rather than merely lenient.
    pub fn pause(&mut self, ids: &[ReplicaId]) {
        assert!(
            ids.len() as u32 <= self.replica_count / 2,
            "only a minority may be paused; the spec claims no liveness otherwise"
        );
        self.paused = ids.to_vec();
    }

    /// Index into `pending` of the `nth` message addressed to `to`.
    fn locate(&self, to: ReplicaId, nth: usize) -> Option<usize> {
        self.pending
            .iter()
            .enumerate()
            .filter(|(_, (dest, _))| *dest == to)
            .map(|(i, _)| i)
            .nth(nth)
    }

    fn absorb(&mut self, sent: Vec<(ReplicaId, Message<Op>)>) {
        self.pending.extend(sent);
    }

    /// Runs one step. A step whose target is absent does nothing, which is
    /// what lets a shrunk schedule stay meaningful.
    pub fn apply(&mut self, step: &Step) {
        let subject = match *step {
            Step::Deliver { to, .. } | Step::Duplicate { to, .. } | Step::Drop { to, .. } => to,
            Step::Timer(r)
            | Step::ClientRequest(r)
            | Step::Commit(r)
            | Step::SendDvc(r)
            | Step::SendSv(r)
            | Step::RetryDeferred(r)
            | Step::PollResendSvc(r) => r,
        };
        if self.paused.contains(&subject) {
            return;
        }
        let mut t: RecordingTransport<Message<Op>> = RecordingTransport::new();
        match *step {
            Step::Deliver { to, nth } | Step::Duplicate { to, nth } => {
                let Some(i) = self.locate(to, nth) else {
                    return;
                };
                let msg = if matches!(step, Step::Deliver { .. }) {
                    self.pending.remove(i).1
                } else {
                    self.pending[i].1.clone()
                };
                if let Some(r) = self.replicas.get_mut(&to) {
                    r.step_deliver(&mut t, msg);
                }
            }
            Step::Drop { to, nth } => {
                if let Some(i) = self.locate(to, nth) {
                    let held = self.pending.remove(i);
                    self.withheld.push(held);
                }
                return;
            }
            Step::Timer(id) => {
                if let Some(r) = self.replicas.get_mut(&id) {
                    r.on_timer_start_view_change(&mut t);
                }
            }
            Step::ClientRequest(id) => {
                let rn = self.next_request;
                self.next_request += 1;
                if let Some(r) = self.replicas.get_mut(&id) {
                    r.on_client_request(&mut t, 1, rn, format!("v{rn}"));
                }
            }
            Step::Commit(id) => {
                if let Some(r) = self.replicas.get_mut(&id) {
                    if let Some(entry) = r.step_execute_op() {
                        self.acknowledged.push((r.commit_number, entry.operation));
                    }
                }
            }
            Step::SendDvc(id) => {
                if let Some(r) = self.replicas.get_mut(&id) {
                    r.step_send_dvc(&mut t);
                }
            }
            Step::SendSv(id) => {
                if let Some(r) = self.replicas.get_mut(&id) {
                    r.step_send_sv(&mut t);
                }
            }
            Step::RetryDeferred(id) => {
                if let Some(r) = self.replicas.get_mut(&id) {
                    r.step_retry_deferred(&mut t);
                }
            }
            Step::PollResendSvc(id) => {
                if let Some(r) = self.replicas.get_mut(&id) {
                    r.poll_resend_svc(&mut t);
                }
            }
        }
        self.absorb(std::mem::take(&mut t.sent));
    }

    /// Restores every withheld message, then leaves the cluster alone and
    /// lets it recover. This is what makes [`check_convergence`] and
    /// [`check_all_or_nothing`] fair things to demand.
    ///
    /// # Why withheld messages come back
    ///
    /// Because that is what the specification means by loss. `messages` is
    /// a map from message to pending delivery count, and a "lost" message
    /// is simply one the checker chose not to deliver — it stays at count
    /// 1 and remains deliverable forever. The spec says so itself:
    ///
    /// > A message never received is equivalent to a message lost.
    /// > However, this doesn't work so well for liveness ... So we use
    /// > weak fairness to make it so a message that can be processed will
    /// > eventually be delivered and processed.
    ///
    /// So `ConvergenceToView` and `OpEventuallyAllOrNothing` are claimed
    /// only under eventual delivery. Demanding them after *permanent* loss
    /// would be asking for a property the specification never states, and
    /// the failures would be about the protocol's design rather than about
    /// this implementation of it.
    ///
    /// Withholding still earns its keep: it is what produces the
    /// interleavings where a replica falls behind, joins a view change
    /// late, or sees messages in an order a healthy network would never
    /// produce. The chaos phase creates those; the heal phase then asks
    /// the question the spec actually answers.
    ///
    /// Draining is not quite enough either, since a replica may be waiting
    /// on a retry rather than on a message. So the healed phase also
    /// models the timers a real deployment runs: drain, poll the SVC
    /// resend, and as a last resort let a view-change timer fire.
    pub fn heal(&mut self, rounds: usize) {
        let restored = std::mem::take(&mut self.withheld);
        self.absorb(restored);
        for _ in 0..rounds {
            self.settle(10_000);
            if check_convergence(self).is_ok() {
                return;
            }

            // A retry timer fires: resend StartViewChange to peers we have
            // not heard from for this view.
            let before = self.fingerprint();
            let mut t: RecordingTransport<Message<Op>> = RecordingTransport::new();
            for id in self.active() {
                if let Some(r) = self.replicas.get_mut(&id) {
                    r.poll_resend_svc(&mut t);
                }
            }
            self.absorb(std::mem::take(&mut t.sent));
            self.settle(10_000);
            if check_convergence(self).is_ok() {
                return;
            }

            // Resending changed nothing, so waiting longer will not help
            // either — the common case being that the primary of the
            // current view is the replica that cannot make progress, and
            // every resend is addressed to it. A view-change timer
            // expires, which is how a real deployment moves past a dead
            // primary. Escalating only on a stalled fingerprint matters:
            // resends aimed at a paused replica look like activity
            // forever, and would otherwise starve this branch.
            if self.fingerprint() != before {
                continue;
            }
            let mut t: RecordingTransport<Message<Op>> = RecordingTransport::new();
            let mut fired = false;
            for id in self.active() {
                if let Some(r) = self.replicas.get_mut(&id) {
                    if r.on_timer_start_view_change(&mut t) {
                        fired = true;
                        break;
                    }
                }
            }
            self.absorb(std::mem::take(&mut t.sent));
            if !fired {
                return;
            }
        }
    }

    /// A cheap summary of every replica's protocol-visible state, used to
    /// tell "the cluster is still working on it" from "the cluster is
    /// stuck". Only needs to change when something real does.
    fn fingerprint(&self) -> Vec<(ReplicaId, u64, Status, u64, u64, bool, bool)> {
        self.replicas
            .values()
            .map(|r| {
                (
                    r.id,
                    r.view_number,
                    r.status,
                    r.op_number,
                    r.commit_number,
                    r.sent_dvc,
                    r.sent_sv,
                )
            })
            .collect()
    }

    /// Delivers everything still pending, firing the local follow-on steps
    /// too, until nothing is left. Bounded, because a bug can leave the
    /// cluster generating messages forever and a soak run must not hang.
    fn settle(&mut self, max_rounds: usize) {
        for _ in 0..max_rounds {
            if self.pending.is_empty() {
                let mut moved = false;
                let mut t: RecordingTransport<Message<Op>> = RecordingTransport::new();
                for id in self.active() {
                    if let Some(r) = self.replicas.get_mut(&id) {
                        moved |= r.step_send_dvc(&mut t);
                        moved |= r.step_send_sv(&mut t);
                        moved |= r.step_retry_deferred(&mut t);
                        moved |= r.step_execute_op().is_some();
                    }
                }
                let sent = std::mem::take(&mut t.sent);
                if !moved && sent.is_empty() {
                    return;
                }
                self.absorb(sent);
                continue;
            }
            let (to, msg) = self.pending.remove(0);
            if self.paused.contains(&to) {
                continue;
            }
            let mut t: RecordingTransport<Message<Op>> = RecordingTransport::new();
            if let Some(r) = self.replicas.get_mut(&to) {
                r.step_deliver(&mut t, msg);
                r.run_to_quiescence(&mut t);
            }
            self.absorb(std::mem::take(&mut t.sent));
        }
    }
}

/// What the oracle found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Violation {
    /// One of the specification's declared `INV`s.
    Invariant { name: &'static str, detail: String },
    /// A structural fact the spec implies but never declares.
    Structure { detail: String },
    /// The cluster did not converge once the network was healed. Not a
    /// safety property — this is the liveness half, and the only oracle
    /// here that can see a stalled view change.
    NoConvergence { detail: String },
    /// `OpEventuallyAllOrNothing`: an acknowledged value ended up on some
    /// replicas but not all, permanently. The spec's other liveness
    /// property, and the one that sees a replica left behind.
    NotAllOrNothing { detail: String },
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Violation::Invariant { name, detail } => write!(f, "{name}: {detail}"),
            Violation::Structure { detail } => write!(f, "malformed replica state: {detail}"),
            Violation::NoConvergence { detail } => {
                write!(f, "cluster did not converge after healing: {detail}")
            }
            Violation::NotAllOrNothing { detail } => {
                write!(f, "OpEventuallyAllOrNothing: {detail}")
            }
        }
    }
}

/// The safety oracle: run after every step.
pub fn check_safety(world: &World) -> Result<(), Violation> {
    no_log_divergence(&world.replicas).map_err(|detail| Violation::Invariant {
        name: "NoLogDivergence",
        detail,
    })?;
    no_replica_more_than_one_view_ahead_of_majority(&world.replicas).map_err(|detail| {
        Violation::Invariant {
            name: "NoReplicaMoreThanOneViewAheadOfMajority",
            detail,
        }
    })?;
    for (op, _) in &world.acknowledged {
        acknowledged_write_on_majority(&world.replicas, *op).map_err(|detail| {
            Violation::Invariant {
                name: "AcknowledgedWritesExistOnMajority",
                detail,
            }
        })?;
    }
    // Implied by the specs but never declared as an INV, so nothing in the
    // model-checking pipeline would flag a violation either.
    for r in world.replicas.values() {
        if r.log.len() as OpNumber != r.op_number {
            return Err(Violation::Structure {
                detail: format!(
                    "replica {} has {} log entries but op_number {}",
                    r.id,
                    r.log.len(),
                    r.op_number
                ),
            });
        }
        if r.commit_number > r.op_number {
            return Err(Violation::Structure {
                detail: format!(
                    "replica {} has commit_number {} > op_number {}",
                    r.id, r.commit_number, r.op_number
                ),
            });
        }
    }
    Ok(())
}

/// `OpEventuallyAllOrNothing`, checked once the network is healed:
///
/// ```tla
/// \A v \in Values :
///     v \in DOMAIN aux_client_acked ~>
///         (\/ \A r \in replicas : PausedOrHasOp(r, v)
///          \/ \A r \in replicas : PausedOrHasNoOp(r, v))
/// ```
///
/// An acknowledged value must end up on *every* replica or on none. A
/// majority is not enough — that is the weaker
/// `AcknowledgedWritesExistOnMajority`, which a replica left permanently
/// behind still satisfies. This is the oracle that sees a lost message the
/// implementation should have retained.
pub fn check_all_or_nothing(world: &World) -> Result<(), Violation> {
    // `PausedOrHasOp(r, v) == ~CanProgress(r) \/ ... \/ ReplicaHasOp(r, v)`
    // — a paused replica is excused, so quantify over the active ones.
    let active = world.active();
    let total = active.len();
    for (_, value) in &world.acknowledged {
        let holders: Vec<ReplicaId> = active
            .iter()
            .filter_map(|id| world.replicas.get(id))
            .filter(|r| r.log.iter().any(|e| &e.operation == value))
            .map(|r| r.id)
            .collect();
        if !holders.is_empty() && holders.len() != total {
            return Err(Violation::NotAllOrNothing {
                detail: format!(
                    "acknowledged value {value:?} is on {holders:?} but not on all \
                     {total} replicas that can make progress"
                ),
            });
        }
    }
    Ok(())
}

/// The liveness oracle: run once, after healing.
pub fn check_convergence(world: &World) -> Result<(), Violation> {
    // `AllReplicasMoveToSameView` says `IF CanProgress(r1) /\ CanProgress(r2)
    // THEN ... ELSE TRUE`, so paused replicas are excused here too.
    let views: Vec<(ReplicaId, u64, Status)> = world
        .active()
        .into_iter()
        .filter_map(|id| world.replicas.get(&id))
        .map(|r| (r.id, r.view_number, r.status))
        .collect();
    if views.is_empty() {
        return Ok(());
    }
    if let Some((id, _, _)) = views.iter().find(|(_, _, s)| *s != Status::Normal) {
        return Err(Violation::NoConvergence {
            detail: format!(
                "replica {id} is still mid-view-change; views/status {:?}",
                views
            ),
        });
    }
    let first = views[0].1;
    if views.iter().any(|(_, v, _)| *v != first) {
        return Err(Violation::NoConvergence {
            detail: format!("replicas hold different views: {views:?}"),
        });
    }
    Ok(())
}

/// A failing run, reduced to something readable.
#[derive(Clone, Debug)]
pub struct Failure {
    pub seed: u64,
    pub violation: Violation,
    /// The shrunk schedule: the shortest sequence still reproducing it.
    pub schedule: Schedule,
    /// Length before shrinking, so a report can say how much was noise.
    pub original_len: usize,
    /// Replicas that took no part in this run.
    pub paused: Vec<ReplicaId>,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "seed {}: {}", self.seed, self.violation)?;
        if !self.paused.is_empty() {
            writeln!(f, "  paused (no_progress): {:?}", self.paused)?;
        }
        writeln!(
            f,
            "  minimal schedule ({} steps, shrunk from {}):",
            self.schedule.len(),
            self.original_len
        )?;
        for (i, s) in self.schedule.iter().enumerate() {
            writeln!(f, "    {i:>3}. {s}")?;
        }
        Ok(())
    }
}

/// How hard to push a single run.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub replica_count: u32,
    /// Steps in the chaos phase.
    pub chaos_steps: usize,
    /// One in this many chaos steps drops a message.
    pub drop_one_in: u32,
    /// One in this many duplicates one.
    pub duplicate_one_in: u32,
    /// One run in this many pauses a replica for its whole duration. Some
    /// bugs need sustained absence rather than reordering; see
    /// [`World::paused`].
    pub pause_one_in: u32,
    pub shrink_budget: usize,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            replica_count: 3,
            chaos_steps: 60,
            drop_one_in: 12,
            duplicate_one_in: 20,
            pause_one_in: 3,
            shrink_budget: 2_000,
        }
    }
}

/// Builds a schedule from a seed, choosing among steps that are plausible
/// given what is currently in flight.
///
/// "Plausible" rather than "enabled": the generator deliberately does not
/// consult the replicas' guards. It proposes, the implementation disposes,
/// and a step that turns out not to apply is a no-op. Consulting the guards
/// would mean the test knew the protocol, which is exactly the knowledge
/// being tested.
pub fn generate(seed: u64, config: &Config) -> (Schedule, Vec<ReplicaId>) {
    let mut rng = Rng::seed(seed);
    let mut schedule = Schedule::new();
    let ids: Vec<ReplicaId> = (1..=config.replica_count).collect();
    // A minority may sit the run out entirely.
    let paused: Vec<ReplicaId> = if rng.chance(1, config.pause_one_in) {
        vec![ids[rng.below(ids.len())]]
    } else {
        Vec::new()
    };
    // Tracked only to aim `nth` somewhere useful; it does not have to be
    // accurate, since a miss is a no-op.
    let mut guess_pending: BTreeMap<ReplicaId, usize> = ids.iter().map(|&i| (i, 0)).collect();

    for _ in 0..config.chaos_steps {
        let who = *rng.pick(&ids).unwrap();
        let queued = guess_pending[&who];
        let step = match rng.below(10) {
            0 => Step::Timer(who),
            1 => Step::ClientRequest(who),
            2 => Step::Commit(who),
            3 => Step::SendDvc(who),
            4 => Step::SendSv(who),
            5 => Step::RetryDeferred(who),
            6 if queued == 0 => Step::PollResendSvc(who),
            _ => {
                let nth = if queued > 0 { rng.below(queued) } else { 0 };
                if rng.chance(1, config.drop_one_in) {
                    Step::Drop { to: who, nth }
                } else if rng.chance(1, config.duplicate_one_in) {
                    Step::Duplicate { to: who, nth }
                } else {
                    Step::Deliver { to: who, nth }
                }
            }
        };
        // Crude bookkeeping: a delivery consumes one, anything that
        // broadcasts adds one per peer.
        match &step {
            Step::Deliver { to, .. } | Step::Drop { to, .. } => {
                let e = guess_pending.get_mut(to).unwrap();
                *e = e.saturating_sub(1);
            }
            Step::Timer(_) | Step::ClientRequest(_) | Step::SendSv(_) => {
                for id in &ids {
                    if *id != who {
                        *guess_pending.get_mut(id).unwrap() += 1;
                    }
                }
            }
            _ => {}
        }
        schedule.push(step);
    }
    (schedule, paused)
}

/// Runs a schedule and reports the first violation, if any.
///
/// `heal` controls whether the convergence oracle runs. Shrinking re-runs
/// with the same setting, so a liveness counterexample shrinks against the
/// liveness oracle and a safety one against safety.
pub fn run(
    schedule: &[Step],
    config: &Config,
    heal: bool,
    paused: &[ReplicaId],
) -> Option<Violation> {
    let mut world = World::new(config.replica_count);
    world.pause(paused);
    for step in schedule {
        world.apply(step);
        if let Err(v) = check_safety(&world) {
            return Some(v);
        }
    }
    if !heal {
        return None;
    }
    world.heal(16);
    if let Err(v) = check_safety(&world) {
        return Some(v);
    }
    if let Err(v) = check_convergence(&world) {
        return Some(v);
    }
    check_all_or_nothing(&world).err()
}

/// One seed, end to end: generate, run, and shrink any failure.
pub fn check_seed(seed: u64, config: &Config) -> Option<Failure> {
    let (schedule, paused) = generate(seed, config);
    let violation = run(&schedule, config, true, &paused)?;
    // Shrink against the same violation *kind*, not merely "some failure",
    // so a schedule is not reduced into a different and easier bug.
    let want = std::mem::discriminant(&violation);
    let minimal = crate::shrink::shrink(&schedule, config.shrink_budget, |candidate| {
        run(candidate, config, true, &paused).is_some_and(|v| std::mem::discriminant(&v) == want)
    });
    Some(Failure {
        seed,
        violation,
        original_len: schedule.len(),
        schedule: minimal,
        paused,
    })
}

/// Sweeps a seed range, returning the first failure.
pub fn check_seeds(seeds: impl IntoIterator<Item = u64>, config: &Config) -> Option<Failure> {
    seeds.into_iter().find_map(|s| check_seed(s, config))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A paused replica takes no part: the spec's `CanProgress(r)` guards
    /// every action, and the liveness oracles excuse it in return.
    #[test]
    fn a_paused_replica_neither_acts_nor_receives() {
        let mut world = World::new(3);
        world.pause(&[3]);
        world.apply(&Step::ClientRequest(1));
        world.heal(16);
        assert_eq!(world.replicas[&3].op_number, 0, "r3 saw nothing");
        assert!(check_safety(&world).is_ok());
        assert!(check_convergence(&world).is_ok(), "r3 is excused");
        assert!(
            check_all_or_nothing(&world).is_ok(),
            "r3 is excused here too"
        );
    }

    /// Pausing a majority would ask for liveness the spec never claims.
    #[test]
    #[should_panic(expected = "only a minority")]
    fn pausing_a_majority_is_rejected() {
        World::new(3).pause(&[1, 2]);
    }

    /// A step whose target is missing must do nothing rather than panic —
    /// the property shrinking depends on.
    #[test]
    fn a_step_with_no_target_is_a_no_op() {
        let mut world = World::new(3);
        for step in [
            Step::Deliver { to: 2, nth: 7 },
            Step::Drop { to: 1, nth: 0 },
            Step::Duplicate { to: 3, nth: 4 },
            Step::Commit(2),
            Step::SendSv(1),
            Step::RetryDeferred(3),
        ] {
            world.apply(&step);
        }
        assert!(check_safety(&world).is_ok());
        assert!(world.pending.is_empty());
    }

    /// The scheduler, not the replica, owns delivery order — so a message
    /// a replica cannot yet use ends up in the replica's own buffer. This
    /// is the code path `vsr-replay` structurally never reaches.
    #[test]
    fn out_of_order_delivery_reaches_the_replicas_retention_buffer() {
        let mut world = World::new(3);
        world.apply(&Step::ClientRequest(1));
        world.apply(&Step::ClientRequest(1));
        // Deliver r2's *second* Prepare first.
        world.apply(&Step::Deliver { to: 2, nth: 1 });
        let held = world.replicas[&2].deferred_len();
        assert_eq!(held, 1, "the overtaking Prepare should be retained");
        // And once its predecessor lands, both apply.
        world.apply(&Step::Deliver { to: 2, nth: 0 });
        world.apply(&Step::RetryDeferred(2));
        assert_eq!(world.replicas[&2].op_number, 2);
        assert_eq!(world.replicas[&2].deferred_len(), 0);
    }

    #[test]
    fn a_healthy_cluster_converges() {
        let mut world = World::new(3);
        world.apply(&Step::ClientRequest(1));
        world.heal(16);
        assert!(check_safety(&world).is_ok());
        assert!(
            check_convergence(&world).is_ok(),
            "{:?}",
            check_convergence(&world)
        );
    }

    /// A stalled view change is a liveness failure, not a safety one: the
    /// invariants are all satisfied and only the convergence oracle sees
    /// it. This is why that oracle is not optional.
    #[test]
    fn convergence_is_the_only_oracle_that_sees_a_stalled_view_change() {
        let mut world = World::new(3);
        world.apply(&Step::Timer(2));
        // Drop every StartViewChange, so no one can gather a quorum.
        for _ in 0..6 {
            world.apply(&Step::Drop { to: 1, nth: 0 });
            world.apply(&Step::Drop { to: 3, nth: 0 });
        }
        assert!(check_safety(&world).is_ok(), "no invariant is violated");
        assert!(matches!(
            check_convergence(&world),
            Err(Violation::NoConvergence { .. })
        ));
    }

    /// The same seed must give the same schedule, or a failure report is
    /// not reproducible.
    #[test]
    fn a_seed_reproduces_its_schedule() {
        let c = Config::default();
        assert_eq!(generate(99, &c).0, generate(99, &c).0);
        assert_ne!(generate(99, &c).0, generate(100, &c).0);
    }
}
