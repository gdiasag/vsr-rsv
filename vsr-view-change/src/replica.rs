//! The replica state machine: one Rust value per TLA+ `r \in replicas`.
//!
//! Every `rep_*` variable in the spec is a *function of replica id*
//! (`rep_status : replicas -> {Normal, ViewChange}`, etc.) because TLA+
//! models the whole distributed system's global state in one specification.
//! [`Replica<Op>`] inverts this: it holds just the fields for *one*
//! replica, which is the natural shape for an actual process/node. The
//! table below lines up each spec variable with its field here.
//!
//! | TLA+ (`rep_x[r]`)        | Rust (`self.x`)     |
//! |----------------------------|----------------------|
//! | `rep_status`                | `status`              |
//! | `rep_log`                   | `log`                 |
//! | `rep_view_number`           | `view_number`         |
//! | `rep_op_number`              | `op_number`           |
//! | `rep_commit_number`          | `commit_number`       |
//! | `rep_peer_op_number`         | `peer_op_number`      |
//! | `rep_last_normal_view`       | `last_normal_view`    |
//! | `rep_sent_svc`               | `sent_svc`            |
//! | `rep_sent_dvc`               | `sent_dvc`            |
//! | `rep_sent_sv`                | `sent_sv`             |
//! | `rep_recv_dvc`               | `recv_dvc`            |
//!
//! `rep_recv_dvc[r]` is a TLA+ *set* of DVC messages, pruned and
//! deduplicated by `UpdateDVCsTracker` on every insert (drop entries with a
//! stale `view_number`, replace any earlier entry from the same `source`).
//! We store it as a `BTreeMap<ReplicaId, DoViewChangeMsg<Op>>` instead: since
//! the source-uniqueness invariant is exactly what `UpdateDVCsTracker`
//! maintains by hand on a `Set`, a map keyed by source enforces it for free
//! and turns an O(n) scan-and-filter into an O(1) insert. This is a
//! *representation* change only — the set of "logically live" DVCs it
//! represents at any point is identical.
//!
//! Three bookkeeping fields exist here with **no TLA+ counterpart**:
//! `svc_received`, `peers`, and `deferred`. See their doc comments for why.
//!
//! ## Message retention
//!
//! In TLA+, `messages` maps each message to a *pending delivery count*. A
//! receive action calls `Discard`, decrementing it to zero; but when **no**
//! action's guard is satisfied, nothing fires and the message simply
//! **stays in the bag at count 1**, eligible forever — so if the replica's
//! state later changes such that a guard becomes true, that same message is
//! delivered then. The spec's own `ReceivePrepareMsg` comment ("Any
//! out-of-order messages can be buffered") is describing exactly this.
//!
//! A `Transport`-based replica has no shared bag to leave messages lying
//! in, so retention is modeled explicitly by [`Replica::deferred`]. Only
//! the message types that can actually be re-enabled are retained;
//! [`Replica::is_deferrable`] tabulates which, and why the rest are
//! provably dead on arrival. This matters beyond fidelity: without it the
//! port cannot replay an arbitrary delivery schedule, because a legal
//! reordering would silently lose messages the spec would deliver.
//!
//! ## What is intentionally *not* modeled
//!
//! Per the spec's own header comment, this file does not implement: commit
//! messages (a liveness optimization), state transfer, the client table,
//! replica/client recovery, or reconfiguration. Those remain open
//! extensions on both sides — see `MAPPING.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::message::{
    DoViewChangeMsg, Message, PrepareMsg, PrepareOkMsg, StartViewChangeMsg, StartViewMsg,
};
use crate::transport::Transport;
use crate::types::{
    majority, primary_for_view, quorum_f, ClientId, CommitNumber, LogEntry, OpNumber, ReplicaId,
    RequestNumber, Status, ViewNumber,
};

/// What became of a message offered to the state machine, mirroring the
/// spec's distinction between an action that consumed a bag entry
/// (`Discard`) and a message no action's guard was satisfied by, which
/// stays in the bag at its current delivery count.
///
/// Unlike `VR_STATE_TRANSFER.tla`, this spec has no action that fires
/// *without* discarding its trigger (there is no `SendGetState`), so
/// `Retained` carries no "but something still happened" flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    /// A receive action fired and discarded the message.
    Consumed,
    /// No action's guard was satisfied; the message stays in the bag.
    Retained,
}

/// One replica's local state and behavior. Corresponds to the projection
/// of every `rep_*` (and view-change bookkeeping) variable onto a single
/// `r`, plus the local actions that read/write only that projection.
#[derive(Clone, Debug)]
pub struct Replica<Op> {
    pub id: ReplicaId,
    replica_count: u32,
    /// All other replica ids. Not a spec variable — the spec instead
    /// quantifies over the global `replicas` set (`\E r \in replicas`,
    /// `Broadcast(msg, source)` iterating `replicas \ {source}`) wherever
    /// it needs "everyone else". A single-replica implementation has no
    /// such global set to consult, so it must know its peer list itself.
    peers: Vec<ReplicaId>,

    pub status: Status,
    pub log: Vec<LogEntry<Op>>,
    pub view_number: ViewNumber,
    pub op_number: OpNumber,
    pub commit_number: CommitNumber,
    /// `rep_peer_op_number[r]`: meaningful only while primary. Keyed by
    /// peer id instead of the spec's total function over all replicas
    /// (which also holds a — never-read — entry for `r` itself).
    pub peer_op_number: HashMap<ReplicaId, OpNumber>,
    pub last_normal_view: ViewNumber,

    pub sent_svc: bool,
    pub sent_dvc: bool,
    pub sent_sv: bool,
    /// `rep_recv_dvc[r]`, represented as described above.
    pub recv_dvc: BTreeMap<ReplicaId, DoViewChangeMsg<Op>>,

    /// Peers whose `StartViewChange` for the *current* `view_number` have
    /// been received. This has no TLA+ variable behind it: the spec's
    /// `SendDVC` instead re-*counts* matching entries in the global
    /// `messages` bag every time it checks its guard
    /// (`Quantify(DOMAIN messages, LAMBDA m : ... messages[m] = 0)`), which
    /// only works because that bag is shared global state visible to every
    /// action. A single replica has no bag to query, so it must remember,
    /// incrementally, who it has already heard from. Cleared whenever
    /// `view_number` advances (see `enter_view_change`), which mirrors the
    /// spec's `SendDVC` guard being implicitly scoped to `m.view_number =
    /// View(r)` — stale-view entries silently stop counting there too.
    svc_received: BTreeSet<ReplicaId>,

    /// Highest client-request id (client, request_number) appended to the
    /// log per client, for de-duplicating retried client requests. **Not
    /// present in the spec** (`ReceiveClientRequest` de-duplicates on the
    /// value `v` itself purely as a *state-space limiter* for the model
    /// checker, via `v \notin DOMAIN aux_client_acked`, not as a
    /// protocol-level client table — the spec explicitly excludes "client
    /// table related stuff"). A real primary needs *some* de-duplication
    /// mechanism to avoid double-appending a retried request, so this
    /// exists as a minimal, practical stand-in; it does not affect any of
    /// the ported safety logic.
    last_request_number: HashMap<ClientId, RequestNumber>,

    /// Messages still "in the bag": offered to the state machine, matched
    /// by no enabled action, and not yet provably dead. See the module
    /// doc's retention section. **Not a spec variable** — it is this
    /// replica's slice of the spec's global `messages` map.
    deferred: Vec<Message<Op>>,
}

/// Newly committed entries, returned by [`Replica::advance_commit`] so the
/// caller can apply them to its application state. Corresponds to the
/// spec's `ExecuteOp`, which is a no-op on application state by design
/// (the spec models only replication, not a state machine) — this crate
/// preserves that by handing committed entries back to the caller instead
/// of guessing what "executing" an `Op` should mean.
pub type Committed<Op> = Vec<LogEntry<Op>>;

impl<Op: Clone> Replica<Op> {
    /// Corresponds to the relevant slice of `Init` for one replica id.
    /// `peers` should be every other replica id (see the `peers` field
    /// doc); `replica_count` is the spec's `ReplicaCount` constant.
    pub fn new(id: ReplicaId, replica_count: u32, peers: Vec<ReplicaId>) -> Self {
        assert!(replica_count > 0);
        assert!(
            id >= 1 && id <= replica_count,
            "replica ids are 1..=ReplicaCount"
        );
        Replica {
            id,
            replica_count,
            peers,
            status: Status::Normal,
            log: Vec::new(),
            view_number: 1,
            op_number: 0,
            commit_number: 0,
            peer_op_number: HashMap::new(),
            last_normal_view: 1,
            sent_svc: false,
            sent_dvc: false,
            sent_sv: false,
            recv_dvc: BTreeMap::new(),
            svc_received: BTreeSet::new(),
            last_request_number: HashMap::new(),
            deferred: Vec::new(),
        }
    }

    /// `IsPrimary(r) == Primary(View(r)) = r`.
    pub fn is_primary(&self) -> bool {
        primary_for_view(self.view_number, self.replica_count) == self.id
    }

    /// `Primary(View(r))`.
    pub fn primary(&self) -> ReplicaId {
        primary_for_view(self.view_number, self.replica_count)
    }

    fn quorum_f(&self) -> u32 {
        quorum_f(self.replica_count)
    }

    fn majority(&self) -> u32 {
        majority(self.replica_count)
    }

    fn broadcast(
        &self,
        transport: &mut impl Transport<Message<Op>>,
        make: impl Fn(ReplicaId) -> Message<Op>,
    ) {
        for &peer in &self.peers {
            transport.send(peer, make(peer));
        }
    }

    // ------------------------------------------------------------------
    // Normal operation
    // ------------------------------------------------------------------

    /// `ReceiveClientRequest`. Returns `false` (and does nothing) if the
    /// enabling conditions aren't met — a normal, expected outcome (e.g.
    /// this replica isn't the primary right now), not an error.
    ///
    /// Deviation from the spec: the spec's dedup guard
    /// (`v \notin DOMAIN aux_client_acked`) is a state-space limiter (see
    /// `last_request_number` doc); here we dedup on `(client_id,
    /// request_number)` instead, which is what a real system needs.
    pub fn on_client_request(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        client_id: ClientId,
        request_number: RequestNumber,
        operation: Op,
    ) -> bool {
        if self.status != Status::Normal || !self.is_primary() {
            return false;
        }
        if let Some(&last) = self.last_request_number.get(&client_id) {
            if request_number <= last {
                return false; // already seen / stale retry
            }
        }

        let entry = LogEntry {
            view_number: self.view_number,
            operation,
            client_id,
            request_number,
        };
        self.log.push(entry.clone());
        self.op_number += 1;
        self.last_request_number.insert(client_id, request_number);

        let view_number = self.view_number;
        let op_number = self.op_number;
        let commit_number = self.commit_number;
        let source = self.id;
        self.broadcast(transport, move |_dest| {
            Message::Prepare(PrepareMsg {
                view_number,
                message: entry.clone(),
                op_number,
                commit_number,
                source,
            })
        });
        self.run_to_quiescence(transport);
        true
    }

    /// `ReceivePrepareMsg`.
    ///
    /// The spec's comment says out-of-order `Prepare`s "can be buffered",
    /// and the bag is what does the buffering: a `Prepare` whose
    /// `m.op_number = rep_op_number[r] + 1` guard fails is simply not
    /// delivered *yet*, staying at delivery count 1 until the gap closes.
    /// That retention is modeled by [`Self::deferred`]; a message that
    /// fails the guard here is returned as [`Delivery::Retained`], not
    /// dropped.
    fn try_prepare(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        m: &PrepareMsg<Op>,
    ) -> Delivery {
        if self.status != Status::Normal {
            return Delivery::Retained;
        }
        if m.view_number != self.view_number {
            return Delivery::Retained;
        }
        if m.op_number != self.op_number + 1 {
            return Delivery::Retained;
        }

        self.log.push(m.message.clone());
        self.op_number = m.op_number;
        self.commit_number = m.commit_number;

        transport.send(
            m.source,
            Message::PrepareOk(PrepareOkMsg {
                view_number: self.view_number,
                op_number: m.op_number,
                source: self.id,
            }),
        );
        Delivery::Consumed
    }

    /// Mapping of `ReceivePrepareOkMsg`.
    ///
    /// This spec's guard is `m.op_number = rep_peer_op_number[r][m.source] + 1`,
    /// a strict successor, unlike `VR_STATE_TRANSFER.tla`'s relaxed
    /// `>`. An ack that arrives ahead of its predecessor therefore fails the
    /// guard and is retained, exactly as the bag retains it, and is re-offered
    /// once the predecessor lands.
    fn try_prepare_ok(&mut self, m: &PrepareOkMsg) -> Delivery {
        if !self.is_primary() || self.status != Status::Normal {
            return Delivery::Retained;
        }
        if m.view_number != self.view_number {
            return Delivery::Retained;
        }
        let expected = self.peer_op_number.get(&m.source).copied().unwrap_or(0) + 1;
        if m.op_number != expected {
            return Delivery::Retained;
        }
        self.peer_op_number.insert(m.source, m.op_number);
        Delivery::Consumed
    }

    /// `IsCommitted(r, op_number)`: does a majority (including the primary
    /// itself, implicitly, since the spec counts over all `replicas`) claim
    /// to have this op?
    fn is_committed(&self, op_number: OpNumber) -> bool {
        let mut count = 1u32; // the primary itself has the op by construction
        for &peer in &self.peers {
            if self.peer_op_number.get(&peer).copied().unwrap_or(0) >= op_number {
                count += 1;
            }
        }
        count >= self.majority()
    }

    /// `ExecuteOp`, exactly once: commits at most a single op and returns
    /// the entry, mirroring the spec's one-op-per-firing action. Replay
    /// drives this directly, so that each committed op is its own state.
    pub fn step_execute_op(&mut self) -> Option<LogEntry<Op>> {
        if !self.is_primary() || self.status != Status::Normal {
            return None;
        }
        if self.commit_number >= self.op_number || !self.is_committed(self.commit_number + 1) {
            return None;
        }
        self.commit_number += 1;
        Some(self.log[(self.commit_number - 1) as usize].clone())
    }

    /// `ExecuteOp` to a fixed point: the convenience a production caller
    /// wants (everything that is ready, in order), built out of repeated
    /// [`Self::step_execute_op`].
    pub fn advance_commit(&mut self) -> Committed<Op> {
        let mut committed = Vec::new();
        while let Some(entry) = self.step_execute_op() {
            committed.push(entry);
        }
        committed
    }

    // ------------------------------------------------------------------
    // View change
    // ------------------------------------------------------------------

    /// `NotInPhaseSVC(r)`: guards `TimerSendSVC` so a timer can't restart a
    /// view change that is already in-flight and waiting on SVC quorum
    /// (only once it's stalled with no progress, or has already moved past
    /// SVC to sending a DVC, should a fresh timer-triggered attempt fire).
    fn not_in_phase_svc(&self) -> bool {
        !self.sent_svc || (self.sent_svc && self.sent_dvc)
    }

    /// Shared state transition for entering (or advancing) a view change,
    /// used by `TimerSendSVC`, `ReceiveHigherSVC`, and `ReceiveHigherDVC`,
    /// which all perform the same five-field update in the spec:
    /// `rep_view_number' = View(r)+1`, `rep_status' = ViewChange`,
    /// `rep_sent_svc' = TRUE`, `rep_sent_dvc' = FALSE`, `rep_sent_sv' =
    /// FALSE`. Also clears `svc_received`, our extra per-view tracker (see
    /// its doc comment for why that's required for fidelity).
    fn enter_view_change(&mut self, new_view: ViewNumber) {
        self.view_number = new_view;
        self.status = Status::ViewChange;
        self.sent_svc = true;
        self.sent_dvc = false;
        self.sent_sv = false;
        self.svc_received.clear();
    }

    /// `TimerSendSVC`. The spec models the timer firing as an
    /// always-available nondeterministic action (bounded only by the
    /// `StartViewOnTimerLimit` state-space limiter); a real caller must
    /// invoke this from an actual timer/timeout. Returns `false` if
    /// `NotInPhaseSVC` doesn't hold (already mid-SVC-phase).
    pub fn on_timer_start_view_change(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
    ) -> bool {
        if self.is_primary() || !self.not_in_phase_svc() {
            return false;
        }
        self.enter_view_change(self.view_number + 1);
        self.broadcast_svc(transport);
        self.run_to_quiescence(transport);
        true
    }

    fn broadcast_svc(&self, transport: &mut impl Transport<Message<Op>>) {
        let view_number = self.view_number;
        let source = self.id;
        self.broadcast(transport, move |_dest| {
            Message::StartViewChange(StartViewChangeMsg {
                view_number,
                source,
            })
        });
    }

    /// Dispatches an incoming `StartViewChange`, covering both
    /// `ReceiveHigherSVC` and `ReceiveMatchingSVC` (the spec splits these
    /// into two actions only because TLA+ actions are guarded
    /// disjunctions, not because the logic doesn't naturally form one
    /// "handle this message" dispatch). A stale (`< view_number`) SVC, or a
    /// same-view SVC arriving while `status = Normal`, is simply not
    /// enabled by either spec action — i.e. dropped — and this does the
    /// same.
    fn try_start_view_change(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        m: &StartViewChangeMsg,
    ) -> Delivery {
        if m.view_number > self.view_number {
            // ReceiveHigherSVC
            self.enter_view_change(self.view_number + 1);
            // `DiscardAndBroadcast(m, ...)` decrements `m` to a delivery
            // count of 0 but leaves the key in the bag — and a count of 0
            // is exactly what `SendDVC`'s query selects on:
            //
            //     Quantify(DOMAIN messages, LAMBDA m :
            //         /\ m.type = StartViewChangeMsg
            //         /\ m.dest = r
            //         /\ m.view_number = View(r)
            //         /\ messages[m] = 0) >= ReplicaCount \div 2
            //
            // So the SVC that triggered this action still counts toward
            // the quorum afterwards — but only when it lines up with the
            // view we just adopted. Under increment mode the new view is
            // `View(r) + 1`, so that holds iff the sender was exactly one
            // view ahead; a sender further ahead leaves `m.view_number >
            // View(r)'` and the message is not counted.
            if m.view_number == self.view_number {
                self.svc_received.insert(m.source);
            }
            self.broadcast_svc(transport);
            return Delivery::Consumed;
        }
        if m.view_number == self.view_number && self.status == Status::ViewChange {
            // ReceiveMatchingSVC
            self.svc_received.insert(m.source);
            return Delivery::Consumed;
        }
        Delivery::Retained
    }

    /// Replacement for `ResendSVC`. The spec's version is enabled whenever
    /// a peer's matching SVC has definitely been lost (computed by
    /// inspecting the global message bag for that peer/view pair — see
    /// `RequiresResend`); a real replica cannot inspect "the network" that
    /// way; it only ever knows "have I heard back from this peer for this
    /// view yet". So this resends to every peer not yet in
    /// `svc_received`, and is meant to be called periodically by a retry
    /// timer (idempotent — cheap to call too often, and cheap for a
    /// receiver to see a duplicate `StartViewChange`, matching
    /// `ReceiveMatchingSVC`'s effect being naturally idempotent).
    pub fn poll_resend_svc(&mut self, transport: &mut impl Transport<Message<Op>>) {
        // `rep_sent_svc[r] = TRUE` is the spec's *only* state guard on
        // `ResendSVC`. Two extra conditions used to live on this line --
        // `status = ViewChange` and `!sent_dvc` -- and both were
        // deviations flagged in review: a replica that has already sent
        // its `DoViewChange` is exactly the one still holding the
        // `StartViewChange` a peer may need, and the spec does not stop it
        // resending. Removed for fidelity.
        //
        // It does *not* make the resend mechanism complete, and the
        // adversarial scheduler shows why (`vsr-schedule`, seed 1133).
        // `RequiresResend`'s second conjunct is "peer has never sent me an
        // SVC at this view", so a peer that joined the view change by
        // receiving a `DoViewChange` -- and therefore broadcast its own
        // SVC on the way in -- looks to everyone like a peer that needs
        // nothing, even when it is the one replica short of SVC quorum.
        // That gap is in the specification, not in this port; see
        // COMPARISON.md.
        if !self.sent_svc {
            return;
        }
        let view_number = self.view_number;
        let source = self.id;
        for &peer in &self.peers {
            if !self.svc_received.contains(&peer) {
                transport.send(
                    peer,
                    Message::StartViewChange(StartViewChangeMsg {
                        view_number,
                        source,
                    }),
                );
            }
        }
    }

    /// `SendDVC`, split out so it can be invoked opportunistically right
    /// exactly as the spec's `Next` presents it: one enabled disjunct the
    /// caller chooses to fire. Returns whether it fired.
    ///
    /// This is deliberately *not* invoked from the `StartViewChange`
    /// handler. `SendDVC` is its own disjunct of `Next`, with its own
    /// state between it and `ReceiveMatchingSVC`, and a generated test
    /// path names it as its own step — folding it into the handler would
    /// make the implementation skip a state the spec passes through.
    /// [`Self::run_to_quiescence`] is where a production caller gets the
    /// old eager behavior back.
    pub fn step_send_dvc(&mut self, transport: &mut impl Transport<Message<Op>>) -> bool {
        if self.status != Status::ViewChange || self.sent_dvc {
            return false;
        }
        if (self.svc_received.len() as u32) < self.quorum_f() {
            return false;
        }
        self.sent_dvc = true;
        let msg = DoViewChangeMsg {
            view_number: self.view_number,
            log: self.log.clone(),
            last_normal_vn: self.last_normal_view,
            op_number: self.op_number,
            commit_number: self.commit_number,
            source: self.id,
        };
        let primary = self.primary();
        if primary == self.id {
            // SendAsReceived(msg) followed by UpdateDVCsTracker: the
            // primary is its own destination, so it processes the DVC
            // immediately rather than round-tripping through the network.
            // Both are part of the single `SendDVC` action; `SendSV` is a
            // separate disjunct and is *not* fired here.
            self.record_dvc(msg);
        } else {
            transport.send(primary, Message::DoViewChange(msg));
        }
        true
    }

    /// `UpdateDVCsTracker(r, m, view_number)`, restricted to the
    /// "insert/replace" half; the "drop stale entries" half is implicit in
    /// the `HashMap<ReplicaId, _>` representation (see the `recv_dvc`
    /// field doc) plus the `>= self.view_number` filter applied wherever
    /// `recv_dvc` is *read* (`ValidDvc`), rather than re-filtered on every
    /// write as the spec does. Net effect is identical: stale-view entries
    /// never count once `view_number` has moved on.
    fn record_dvc(&mut self, m: DoViewChangeMsg<Op>) {
        self.recv_dvc.insert(m.source, m);
    }

    /// `ValidDvc(r, m) == m.view_number >= View(r)`.
    fn valid_dvcs(&self) -> impl Iterator<Item = &DoViewChangeMsg<Op>> {
        let view_number = self.view_number;
        self.recv_dvc
            .values()
            .filter(move |m| m.view_number >= view_number)
    }

    /// Dispatches an incoming `DoViewChange`, covering `ReceiveHigherDVC`
    /// and `ReceiveMatchingDVC` (same rationale as `on_start_view_change`).
    /// Note `ReceiveMatchingDVC` in the spec records the DVC unconditional
    /// on `rep_status[r]` — a replica already back to `Normal` can still
    /// usefully record a late DVC in case it needs it again — so this
    /// does not gate on `status` either.
    fn try_do_view_change(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        m: &DoViewChangeMsg<Op>,
    ) -> Delivery {
        if m.view_number > self.view_number {
            // ReceiveHigherDVC
            self.enter_view_change(self.view_number + 1);
            self.record_dvc(m.clone());
            self.broadcast_svc(transport);
            return Delivery::Consumed;
        }
        if m.view_number == self.view_number {
            // ReceiveMatchingDVC
            self.record_dvc(m.clone());
            return Delivery::Consumed;
        }
        Delivery::Retained
    }

    /// `HighestViewNumber(r)`, `HighestLog(r)`, `HighestOpNumber(r)`,
    /// `HighestCommitNumber(r)` combined. The spec picks each via `CHOOSE`
    /// over independent maximality conditions; `CHOOSE` is well-defined
    /// there only because `ReceivedDVCsAllSameView` (an invariant the spec
    /// notes "can be violated, disable unless you want to see a
    /// counterexample") is expected to make the choice unique in practice.
    /// We compute the same three maxima directly via `max_by_key`, which
    /// is total and deterministic regardless of uniqueness (ties resolved
    /// by `recv_dvc`'s ordered iteration, i.e. by highest source id — a
    /// `BTreeMap` precisely so this is reproducible across runs, which a
    /// `HashMap`'s randomized iteration order would not be), so this
    /// never panics even if `ReceivedDVCsAllSameView` were violated —
    /// slightly more defensive than the spec's `CHOOSE`, which is
    /// undefined behavior in TLA+ if no unique choice exists.
    fn compute_sv_state(&self) -> Option<(ViewNumber, Vec<LogEntry<Op>>, OpNumber, CommitNumber)> {
        let new_view = self.valid_dvcs().map(|m| m.view_number).max()?;
        let best_log_msg = self
            .valid_dvcs()
            .max_by_key(|m| (m.last_normal_vn, m.op_number))?;
        let new_log = best_log_msg.log.clone();
        let new_op = new_log.len() as OpNumber;
        let new_commit = self.valid_dvcs().map(|m| m.commit_number).max()?;
        Some((new_view, new_log, new_op, new_commit))
    }

    /// `SendSV`, as an explicit single-action step. Same rationale as
    /// [`Self::step_send_dvc`]: it is its own disjunct of `Next`, so the
    /// `DoViewChange` handler does not fire it. Returns whether it fired.
    pub fn step_send_sv(&mut self, transport: &mut impl Transport<Message<Op>>) -> bool {
        if self.status != Status::ViewChange || self.sent_sv {
            return false;
        }
        if (self.valid_dvcs().count() as u32) < self.majority() {
            return false;
        }
        let Some((new_view, new_log, new_op, new_commit)) = self.compute_sv_state() else {
            return false;
        };

        self.status = Status::Normal;
        self.view_number = new_view;
        self.log = new_log.clone();
        self.op_number = new_op;
        self.peer_op_number.clear();
        self.commit_number = new_commit;
        self.sent_sv = true;
        self.last_normal_view = new_view;
        self.recv_dvc.clear();

        let source = self.id;
        self.broadcast(transport, move |_dest| {
            Message::StartView(StartViewMsg {
                view_number: new_view,
                log: new_log.clone(),
                op_number: new_op,
                commit_number: new_commit,
                source,
            })
        });
        true
    }

    /// `ReceiveSV`.
    fn try_start_view(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        m: &StartViewMsg<Op>,
    ) -> Delivery {
        if m.view_number < self.view_number {
            return Delivery::Retained;
        }
        let old_commit_number = self.commit_number; // read before overwriting, per spec's unprimed RHS

        self.status = Status::Normal;
        self.view_number = m.view_number;
        self.log = m.log.clone();
        self.op_number = m.op_number;
        self.commit_number = m.commit_number;
        self.last_normal_view = m.view_number;
        self.recv_dvc.clear();
        self.sent_svc = false;
        self.sent_dvc = false;
        self.sent_sv = false;
        self.svc_received.clear();

        if old_commit_number < m.op_number {
            transport.send(
                self.primary(),
                Message::PrepareOk(PrepareOkMsg {
                    view_number: m.view_number,
                    op_number: m.op_number,
                    source: self.id,
                }),
            );
        }
        Delivery::Consumed
    }

    // ------------------------------------------------------------------
    // Delivery, deferral, and retry
    // ------------------------------------------------------------------

    /// Offers one message to every applicable receive action, exactly as
    /// the model checker offers a bag entry to every action whose guard
    /// mentions that message type.
    fn try_deliver(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        msg: &Message<Op>,
    ) -> Delivery {
        match msg {
            Message::Prepare(m) => self.try_prepare(transport, m),
            Message::PrepareOk(m) => self.try_prepare_ok(m),
            Message::StartViewChange(m) => self.try_start_view_change(transport, m),
            Message::DoViewChange(m) => self.try_do_view_change(transport, m),
            Message::StartView(m) => self.try_start_view(transport, m),
        }
    }

    /// Whether a retained message could ever satisfy a guard again.
    ///
    /// The decisive fact is that `rep_view_number[r]` never decreases:
    /// every action that assigns it sets it to `View(r) + 1` or to a value
    /// taken from a message with a strictly higher view. Given that:
    ///
    /// | Type | Can a retained copy be re-enabled? |
    /// |---|---|
    /// | `Prepare` | **Yes.** `ReceivePrepareMsg` needs `m.op_number = rep_op_number[r] + 1`, so a `Prepare` that arrived ahead of its predecessor becomes deliverable once `rep_op_number[r]` catches up; and a replica in `ViewChange` at view `V` can return to `Normal` at `V` via `SendSV`/`ReceiveSV`. Dead only below the current view. |
    /// | `PrepareOk` | **Yes.** This spec's guard is the strict successor `m.op_number = rep_peer_op_number[r][m.source] + 1` (contrast `VR_STATE_TRANSFER.tla`'s `>`), so an out-of-order ack is likewise re-enabled once the gap closes. Dead only below the current view. |
    /// | `StartViewChange` | No. `m.view_number > View(r)` fires `ReceiveHigherSVC` immediately (no status guard); the `=` case needs `ViewChange` at that view, and a replica at view `V` in `Normal` can only reach `ViewChange` by *strictly increasing* its view (`TimerSendSVC` and both `ReceiveHigher*` actions all move to `View(r) + 1`), so `V` never becomes matchable again. |
    /// | `DoViewChange` | No. `ReceiveMatchingDVC` has no status guard in this spec, so every DVC with `m.view_number >= View(r)` is enabled on arrival; retained implies `m.view_number < View(r)`, which monotonicity makes permanent. |
    /// | `StartView` | No. `ReceiveSV`'s only guard is `m.view_number >= View(r)`; same argument. |
    fn is_deferrable(&self, msg: &Message<Op>) -> bool {
        match msg {
            Message::Prepare(m) => m.view_number >= self.view_number,
            Message::PrepareOk(m) => m.view_number >= self.view_number,
            Message::StartViewChange(_) | Message::DoViewChange(_) | Message::StartView(_) => false,
        }
    }

    /// Drops deferred messages that view monotonicity has made permanently
    /// unenabled. A soundness-preserving prune, not a retention policy:
    /// each dropped message provably satisfies no guard in any reachable
    /// future state.
    fn prune_deferred(&mut self) {
        let view_number = self.view_number;
        self.deferred.retain(|msg| match msg {
            Message::Prepare(m) => m.view_number >= view_number,
            Message::PrepareOk(m) => m.view_number >= view_number,
            _ => {
                debug_assert!(false, "non-deferrable message was deferred");
                false
            }
        });
    }

    /// Re-offers deferred messages, firing **at most one** receive action,
    /// and reports whether one fired. This is the single-step form: a
    /// deferred message becoming deliverable *is* an ordinary receive
    /// action in the spec (`ReceivePrepareMsg` and friends deliver a bag
    /// entry whose guard has finally become true), so it must be its own
    /// step and its own state.
    pub fn step_retry_deferred(&mut self, transport: &mut impl Transport<Message<Op>>) -> bool {
        self.prune_deferred();
        for i in 0..self.deferred.len() {
            let msg = self.deferred[i].clone();
            if let Delivery::Consumed = self.try_deliver(transport, &msg) {
                self.deferred.remove(i);
                return true;
            }
        }
        false
    }

    /// Offers one message to the state machine, firing **at most one**
    /// receive action; retains it if no action was enabled and
    /// [`Self::is_deferrable`] shows it could still become enabled.
    /// Returns whether an action fired.
    ///
    /// This is the replay entry point: exactly one disjunct of `Next`, so
    /// one generated path step maps to one call. Production callers want
    /// [`Self::handle_message`], which adds the follow-on steps.
    pub fn step_deliver(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        msg: Message<Op>,
    ) -> bool {
        match self.try_deliver(transport, &msg) {
            Delivery::Consumed => true,
            Delivery::Retained => {
                if self.is_deferrable(&msg) {
                    self.deferred.push(msg);
                }
                false
            }
        }
    }

    /// Fires every locally-enabled step repeatedly until none is: the
    /// "run to local quiescence" behavior a production caller wants, and
    /// the place where the eagerness removed from the message handlers now
    /// lives. Replay uses the `step_*` methods instead, one at a time.
    ///
    /// `ExecuteOp` is deliberately excluded, as in the spec it is not a
    /// consequence of receiving anything; callers drive
    /// [`Self::advance_commit`] from their own loop.
    pub fn run_to_quiescence(&mut self, transport: &mut impl Transport<Message<Op>>) {
        loop {
            let progressed = self.step_send_dvc(transport)
                | self.step_send_sv(transport)
                | self.step_retry_deferred(transport);
            if !progressed {
                return;
            }
        }
    }

    /// The production entry point for an incoming network message: covers
    /// every message-triggered action (`ReceivePrepareMsg`,
    /// `ReceivePrepareOkMsg`, `Receive*SVC`, `Receive*DVC`, `ReceiveSV`),
    /// then runs the resulting local steps to quiescence.
    ///
    /// A message no action is enabled for is retained rather than dropped,
    /// when the table on [`Self::is_deferrable`] shows it could still
    /// become enabled — that is what keeps this port faithful under
    /// arbitrary delivery orders, which is precisely what the bag allows
    /// and what a reordering test schedule will produce.
    ///
    /// Timer-triggered actions ([`Self::on_timer_start_view_change`],
    /// [`Self::poll_resend_svc`]) and the commit-advancing action
    /// ([`Self::advance_commit`]) are not message-driven in the spec either
    /// (no `\E m \in DOMAIN messages` in their guard), so they are
    /// intentionally not folded in here — callers invoke them from their
    /// own timer/poll loop.
    pub fn handle_message(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        msg: Message<Op>,
    ) {
        self.step_deliver(transport, msg);
        self.run_to_quiescence(transport);
    }

    /// The messages currently retained as undelivered — this replica's
    /// slice of the spec's `messages` bag. Exposed so a replay driver can
    /// pick which retained message a path step refers to, and so tests can
    /// assert on retention directly.
    pub fn deferred(&self) -> &[Message<Op>] {
        &self.deferred
    }

    /// Number of messages currently retained as undelivered.
    pub fn deferred_len(&self) -> usize {
        self.deferred.len()
    }
}
