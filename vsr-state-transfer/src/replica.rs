//! The `VR_STATE_TRANSFER.tla` replica state machine.
//!
//! Read [`crate::types`]'s module doc first: it tabulates the places
//! this spec differs from `VR_INC_RESEND.tla` (the `vsr-view-change`
//! crate). Every one of them is
//! restated below at its point of use.
//!
//! # Message retention: the one structural obligation this spec adds
//!
//! In TLA+, `messages` is a map from message to *pending delivery count*.
//! An action that receives a message normally calls `Discard`, decrementing
//! it to zero. But when **no** action's guard is satisfied, nothing fires
//! and the message simply **stays in the bag at count 1**, remaining
//! eligible forever — so if the replica's state later changes such that a
//! guard becomes true, that same message is delivered then.
//!
//! The `vsr-view-change` crate models the same obligation for
//! `VR_INC_RESEND.tla`,
//! where `Prepare` and `PrepareOk` are likewise retained (that spec's
//! strict-successor guards mean an overtaking message is held, not lost).
//! What is new *here* is that `SendGetState` is built on retention — it is
//! the only receive action in either spec that fires *without* discarding
//! its trigger:
//!
//! ```tla
//! SendGetState ==
//!     ...
//!     /\ rep_status' = [rep_status EXCEPT ![r] = StateTransfer]
//!     /\ SendOnce([type |-> GetStateMsg, ...])
//!     /\ UNCHANGED << rep_log, rep_view_number, ... >>   \* note: no Discard, messages only grows
//! ```
//!
//! The triggering `Prepare` stays in the bag precisely so that, once
//! `ReceiveNewState` has closed the gap, that same `Prepare` is delivered
//! again — this time satisfying `ReceivePrepareMsg`. Without retention the
//! operation that motivated the transfer would be lost, and state transfer
//! would accomplish nothing. A `Transport`-based replica has no shared bag
//! to leave messages lying in, so retention is modeled explicitly by
//! [`Replica::deferred`].
//!
//! ## Which message types need deferring, and which are provably dead
//!
//! Deferring everything would be unfaithful in the other direction (it
//! would retain messages the spec can never redeliver) and unbounded. The
//! decisive fact is that **`rep_view_number[r]` never decreases**: every
//! action assigning it sets it to `View(r)+1`, to some `m.view_number >
//! View(r)`, or to a value it just adopted. Given that:
//!
//! | Type | Retained-but-not-enabled can be re-enabled later? |
//! |---|---|
//! | `Prepare` | **Yes** — deferred. Same view with an op gap becomes deliverable as `rep_op_number[r]` catches up; higher view is the `SendGetState` path above. |
//! | `GetState` | **Yes** — deferred. Guard needs `rep_status[r] = Normal /\ View(r) = m.view_number /\ rep_op_number[r] > m.op_number`; a replica at `m.view_number` in `ViewChange` can return to `Normal` *at the same view* via `SendSV` (which leaves `rep_view_number` `UNCHANGED`) or `ReceiveSV`, and its op number can grow. |
//! | `NewState` | **Yes** — deferred. Guard needs `rep_status[r] = StateTransfer`; a replica not currently transferring may enter `StateTransfer` later while still below `m.view_number`. |
//! | `PrepareOk` | No — dropped. Requires `IsNormalPrimary(r) /\ m.view_number = View(r)`. A `PrepareOk` for view `V` can only exist after `r` itself broadcast `StartView(V)` (the only sources are `ReceivePrepareMsg` on a `Prepare(V)` and `ReceiveSV` on a `StartView(V)`, both of which `r` must have sent), so `View(r) >= V` already on arrival; `View(r) > V` is dead, and at `View(r) = V` the replica is a normal primary and cannot return to `ViewChange`/`StateTransfer` at `V`. Stale `m.op_number` is dead as `rep_peer_op_number` only resets at a strictly higher view. **This turns on this spec's relaxed `m.op_number > tracked` guard**, which accepts an overtaking ack outright; under `VR_INC_RESEND.tla`'s `= tracked + 1` the same message must be retained, which is why `vsr-view-change` defers it and this port does not. |
//! | `StartViewChange` | No — dropped. `m.view_number > View(r)` fires `ReceiveHigherSVC` immediately (no status guard); `=` needs `ViewChange`, and a replica at view `V` in `Normal` can only reach `ViewChange` by *strictly increasing* its view, so `V` never becomes matchable again; `<` is dead. |
//! | `DoViewChange` | No — dropped. Identical argument to `StartViewChange`. |
//! | `StartView` | No — dropped. `>` fires immediately (no status guard); `=` needs `ViewChange` at that view, unreachable by the same monotonicity argument. |
//!
//! Deferred entries are pruned the moment monotonicity makes them dead
//! (see [`Replica::prune_deferred`]), which bounds the buffer in practice
//! without imposing any policy the spec does not have. A production
//! deployment would additionally need a hard cap; that is left to the
//! caller rather than invented here, since the spec's bag is unbounded.
//!
//! # Two Rust-only fields replacing bag queries
//!
//! Unlike `VR_INC_RESEND.tla`, this spec has **no** `rep_recv_dvc`
//! variable. `SendDVC` and `SendSV` instead query the global bag for
//! *already-delivered* messages — the bag can still answer, because
//! `Discard` only decrements a count, it never removes the key:
//!
//! ```tla
//! ValidDvc(r, m) ==
//!     /\ m.view_number = View(r)
//!     /\ m.type = DoViewChangeMsg
//!     /\ m.dest = r
//!     /\ messages[m] = 0          \* i.e. "already delivered to me"
//! ```
//!
//! A single replica has no such bag, so [`Replica::svc_received`] and
//! [`Replica::recv_dvc`] record locally exactly what those two queries
//! count. Because both queries use **exact** view equality (contrast
//! `vsr-view-change`'s `>=`), and views never decrease, both can be
//! cleared outright on every view change with no loss of fidelity.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::message::{
    DoViewChangeMsg, GetStateMsg, Message, NewStateMsg, PrepareMsg, PrepareOkMsg,
    StartViewChangeMsg, StartViewMsg,
};
use crate::types::{
    majority, primary_for_view, quorum_f, CommitNumber, LogEntry, OpNumber, ReplicaId, Status,
    ViewNumber,
};
use crate::transport::Transport;

/// What became of a message offered to the state machine, mirroring the
/// spec's distinction between an action that calls `Discard` and one that
/// leaves the bag entry intact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    /// A receive action fired and discarded the message.
    Consumed,
    /// The message remains in the bag. `fired` distinguishes the
    /// `SendGetState` case (an action ran, changing state, but did not
    /// discard) from "no guard was satisfied".
    Retained { fired: bool },
}

/// One replica's local state and behavior under `VR_STATE_TRANSFER.tla`.
#[derive(Clone, Debug)]
pub struct Replica<Op> {
    pub id: ReplicaId,
    replica_count: u32,
    /// The spec instead quantifies over the global `replicas` set; a single
    /// node must know its own peer list. Not a spec variable.
    peers: Vec<ReplicaId>,

    pub status: Status,
    pub log: Vec<LogEntry<Op>>,
    pub view_number: ViewNumber,
    pub op_number: OpNumber,
    pub commit_number: CommitNumber,
    /// `rep_peer_op_number[r]`, keyed by peer. The spec's version is a
    /// total function over all replicas including `r` itself; that
    /// self-entry is provably never written (see [`Replica::is_committed`])
    /// so it is simply absent here.
    pub peer_op_number: HashMap<ReplicaId, OpNumber>,
    pub last_normal_view: ViewNumber,

    pub sent_dvc: bool,
    pub sent_sv: bool,

    /// Local stand-in for `SendDVC`'s bag query. See module doc.
    svc_received: BTreeSet<ReplicaId>,
    /// Local stand-in for `ValidDvc` / `HighestLog` / `HighestCommitNumber`.
    /// Keyed by source: the bag deduplicates identical records, and two
    /// DVCs from one source for one view are the same record.
    recv_dvc: BTreeMap<ReplicaId, DoViewChangeMsg<Op>>,

    /// Messages still "in the bag": received but not consumed by any
    /// enabled action, and not yet provably dead. See module doc.
    deferred: Vec<Message<Op>>,
}

/// Newly committed entries, returned by [`Replica::advance_commit`].
///
/// `ExecuteOp` is a structural no-op on application state in the spec —
/// this module's header lists "application state" among its explicit
/// exclusions — so committed entries are handed back to the caller rather
/// than applied to a state machine this port does not model.
pub type Committed<Op> = Vec<LogEntry<Op>>;

impl<Op: Clone> Replica<Op> {
    /// `Init`, projected onto one replica id.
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
            sent_dvc: false,
            sent_sv: false,
            svc_received: BTreeSet::new(),
            recv_dvc: BTreeMap::new(),
            deferred: Vec::new(),
        }
    }

    pub fn primary(&self) -> ReplicaId {
        primary_for_view(self.view_number, self.replica_count)
    }

    /// `IsNormalPrimary(r) == Primary(View(r)) = r /\ rep_status[r] = Normal`.
    pub fn is_normal_primary(&self) -> bool {
        self.primary() == self.id && self.status == Status::Normal
    }

    /// `IsNormalBackup(r) == ~Primary(View(r)) = r /\ rep_status[r] = Normal`.
    pub fn is_normal_backup(&self) -> bool {
        self.primary() != self.id && self.status == Status::Normal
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

    // ==================================================================
    // Normal operation
    // ==================================================================

    /// `ReceiveClientRequest`.
    ///
    /// There is deliberately **no** request de-duplication here, not even
    /// the best-effort `(client_id, request_number)` map that
    /// `vsr-view-change`'s `Replica` adds on top of its own spec. That
    /// addition was already flagged there as outside the spec; here it is
    /// omitted entirely, because this spec's `LogEntryType ==
    /// [operation: Values]` has no field to key on — supplying one would
    /// mean inventing state the messages cannot carry. The spec's own
    /// guard `v \notin DOMAIN aux_client_acked` is, per its comment,
    /// "required for invariants", i.e. a state-space limiter for the model
    /// checker, not a protocol rule; it has no runtime counterpart.
    /// Idempotent client requests must be solved above this port, exactly
    /// as the spec leaves them to the client table it excludes.
    pub fn on_client_request(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        operation: Op,
    ) -> bool {
        if !self.is_normal_primary() {
            return false;
        }
        let entry = LogEntry { operation };
        self.log.push(entry.clone());
        self.op_number += 1;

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

    /// `ReceivePrepareMsg` and `SendGetState`. Both are guarded reactions
    /// to the same `Prepare`, so they form one dispatch here — the spec
    /// splits them only because a TLA+ action is a single guarded relation.
    ///
    /// Returns [`Delivery::Consumed`] only for the `ReceivePrepareMsg`
    /// branch. The `SendGetState` branch returns `Retained { fired: true }`
    /// because the spec does not discard the trigger (see module doc);
    /// that retention is what makes state transfer complete the operation
    /// later.
    ///
    /// A `Prepare` matching neither branch — for instance a higher view
    /// with only a one-op gap (`m.op_number = rep_op_number[r] + 1`, which
    /// fails `SendGetState`'s strict `>` and fails `ReceivePrepareMsg`'s
    /// view equality) — satisfies no action in the spec either. It is
    /// retained, not dropped, exactly as the bag would.
    fn try_prepare(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        m: &PrepareMsg<Op>,
    ) -> Delivery {
        if self.is_normal_backup()
            && m.view_number == self.view_number
            && m.op_number == self.op_number + 1
        {
            // --- ReceivePrepareMsg ---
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
            return Delivery::Consumed;
        }

        if self.is_normal_backup()
            && m.view_number > self.view_number
            && m.op_number > self.op_number + 1
        {
            // --- SendGetState ---
            // Note: rep_view_number is NOT updated here. The replica adopts
            // StateTransfer status while staying in its old view; it only
            // moves to m.view_number when ReceiveNewState lands. The spec
            // is explicit that this is to "avoid interleaving of view
            // changes and state transfer such that a StartView or NewState
            // message could overwrite data that would lead to data loss".
            self.status = Status::StateTransfer;
            let view_number = m.view_number;
            // op_number carries the requester's COMMIT number, not its op
            // number: `op_number |-> rep_commit_number[r]`.
            let op_number = self.commit_number;
            let source = self.id;
            self.broadcast(transport, move |_dest| {
                Message::GetState(GetStateMsg {
                    view_number,
                    op_number,
                    source,
                })
            });
            return Delivery::Retained { fired: true };
        }

        Delivery::Retained { fired: false }
    }

    /// `ReceivePrepareOkMsg`.
    ///
    /// The guard is `m.op_number > rep_peer_op_number[r][m.source]` —
    /// strictly greater, **not** `= tracked + 1` as in
    /// `VR_INC_RESEND.tla`. Per the spec's comment, this is so that a
    /// `PrepareOk` sent in response to a `StartView` is accepted even
    /// though it skips ahead of whatever was tracked before
    /// `rep_peer_op_number` was reset.
    fn try_prepare_ok(&mut self, m: &PrepareOkMsg) -> Delivery {
        if !self.is_normal_primary() || m.view_number != self.view_number {
            return Delivery::Retained { fired: false };
        }
        let tracked = self.peer_op_number.get(&m.source).copied().unwrap_or(0);
        if m.op_number <= tracked {
            return Delivery::Retained { fired: false };
        }
        self.peer_op_number.insert(m.source, m.op_number);
        Delivery::Consumed
    }

    /// `IsCommitted(r, op_number)`:
    ///
    /// ```tla
    /// Quantify(replicas, LAMBDA peer : rep_peer_op_number[r][peer] >= op_number)
    ///     >= ReplicaCount \div 2
    /// ```
    ///
    /// The threshold is `f`, not `f + 1`, because the quantification ranges
    /// over *all* replicas while `rep_peer_op_number[r][r]` is provably
    /// always `0`: it is written only by `ReceivePrepareOkMsg` at
    /// `![r][m.source]`, and no replica ever sends itself a `PrepareOk`
    /// (`Broadcast` excludes the source, and `ReceiveSV`'s reply goes to
    /// `Primary(m.view_number)`, which is never the broadcaster). So the
    /// count is effectively over peers, and `f` acked peers plus the
    /// primary itself is a majority.
    fn is_committed(&self, op_number: OpNumber) -> bool {
        let acked_peers = self
            .peers
            .iter()
            .filter(|&&p| self.peer_op_number.get(&p).copied().unwrap_or(0) >= op_number)
            .count() as u32;
        acked_peers >= self.quorum_f()
    }

    /// `ExecuteOp`, draining as far as consecutively possible per call.
    ///
    /// [`Self::step_execute_op`] is the spec's one-op-per-firing action;
    /// this drains it to a fixed point for production callers.
    pub fn advance_commit(&mut self) -> Committed<Op> {
        let mut committed = Vec::new();
        while let Some(entry) = self.step_execute_op() {
            committed.push(entry);
        }
        committed
    }

    /// `ExecuteOp`, exactly once. Replay drives this directly so that each
    /// committed op is its own state.
    pub fn step_execute_op(&mut self) -> Option<LogEntry<Op>> {
        if !self.is_normal_primary() {
            return None;
        }
        if self.commit_number >= self.op_number || !self.is_committed(self.commit_number + 1) {
            return None;
        }
        self.commit_number += 1;
        Some(self.log[(self.commit_number - 1) as usize].clone())
    }

    // ==================================================================
    // State transfer
    // ==================================================================

    /// `ReceiveGetState`.
    ///
    /// Replies only when strictly ahead of the requested op number. The
    /// spec flags this as a scoped simplification in its own words: it
    /// "ignores GetState messages with an op number that is higher or equal
    /// to its own (this is an optimzation for the spec, an implementation
    /// would need to take into account the situation where the message
    /// op-number is lower than its own, but a matching one would be ok)".
    /// Reproduced exactly rather than "improved", since any handling of the
    /// other cases would be unspecified behavior.
    ///
    /// The reply carries `log` entries `m.op_number + 1 ..= rep_op_number[r]`.
    fn try_get_state(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        m: &GetStateMsg,
    ) -> Delivery {
        if self.status != Status::Normal
            || self.view_number != m.view_number
            || self.op_number <= m.op_number
        {
            return Delivery::Retained { fired: false };
        }
        let first_op = m.op_number + 1;
        let log_slice: Vec<LogEntry<Op>> =
            self.log[(first_op - 1) as usize..self.op_number as usize].to_vec();
        transport.send(
            m.source,
            Message::NewState(NewStateMsg {
                view_number: self.view_number,
                log: log_slice,
                first_op,
                op_number: self.op_number,
                commit_number: self.commit_number,
                source: self.id,
            }),
        );
        Delivery::Consumed
    }

    /// `ReceiveNewState`.
    ///
    /// ```tla
    /// rep_log' = [rep_log EXCEPT ![r] =
    ///     [on \in 1..m.op_number |->
    ///         IF on < m.first_op THEN rep_log[r][on] ELSE m.log[on]]]
    /// ```
    ///
    /// i.e. keep own entries below `first_op`, then splice in the
    /// transferred suffix — which both fills gaps and **overwrites** any
    /// divergent uncommitted tail, since `first_op` is one past the
    /// requester's *commit* number.
    ///
    /// `rep_peer_op_number` and the view-change flags (`rep_sent_dvc`,
    /// `rep_sent_sv`) are `UNCHANGED` here; deliberately not touched.
    fn try_new_state(&mut self, m: &NewStateMsg<Op>) -> Delivery {
        if self.status != Status::StateTransfer || m.view_number <= self.view_number {
            return Delivery::Retained { fired: false };
        }
        // The spec's splice reads `rep_log[r][on]` for `on \in 1..m.first_op-1`
        // and `m.log[on]` for `on \in m.first_op..m.op_number`. Both are
        // *undefined* in TLA+ if the corresponding function's domain is
        // too small, and `ReceiveNewState`'s guard does not exclude that:
        // `m.first_op` derives from the requester's commit number at
        // `SendGetState` time, which a `StartView` carrying a lower
        // `commit_number` can since have undercut. Rather than mirror the
        // undefinedness — which in Rust means a silently short log, an
        // `op_number` past its end, and a panic several actions later —
        // treat it as not enabled. Nothing is written, and the message
        // stays retained exactly as a message no action fires for would.
        let own_prefix = (m.first_op - 1) as usize;
        let span = (m.op_number + 1 - m.first_op) as usize;
        if self.log.len() < own_prefix || m.log.len() != span {
            debug_assert!(
                false,
                "NewState splice is undefined in the spec here: log len {} vs first_op {}, \
                 payload len {} vs span {}",
                self.log.len(),
                m.first_op,
                m.log.len(),
                span
            );
            return Delivery::Retained { fired: false };
        }

        self.status = Status::Normal;
        self.view_number = m.view_number;
        self.last_normal_view = m.view_number;

        let mut new_log = std::mem::take(&mut self.log);
        new_log.truncate((m.first_op - 1) as usize);
        new_log.extend(m.log.iter().cloned());
        self.log = new_log;

        self.op_number = m.op_number;
        self.commit_number = m.commit_number;
        debug_assert_eq!(self.log.len() as OpNumber, self.op_number);
        Delivery::Consumed
    }

    // ==================================================================
    // View change
    // ==================================================================

    /// The state update shared by `TimerSendSVC`, `ReceiveHigherSVC`, and
    /// `ReceiveHigherDVC`: adopt `new_view`, go to `ViewChange`, and
    /// `ResetSentVars`.
    ///
    /// Unlike `vsr-view-change`'s counterpart this lands on `new_view`
    /// **verbatim** (jump mode); callers pass `View(r) + 1` for the timer
    /// and `m.view_number` for the two message-driven actions, matching the
    /// spec's own assignments.
    ///
    /// `svc_received` and `recv_dvc` are cleared because both stand in for
    /// bag queries that use exact view equality; with views monotonically
    /// increasing, nothing recorded under the old view can ever count
    /// again.
    fn enter_view_change(&mut self, new_view: ViewNumber) {
        self.view_number = new_view;
        self.status = Status::ViewChange;
        self.sent_dvc = false;
        self.sent_sv = false;
        self.svc_received.clear();
        self.recv_dvc.clear();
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

    /// `TimerSendSVC`.
    ///
    /// The only guard is `~IsNormalPrimary(r)` — there is no
    /// `NotInPhaseSVC`-style restriction as in `VR_INC_RESEND.tla`,
    /// because this spec has no SVC resend mechanism. Its comment: "The
    /// NEWVIEWCHANGE mode dictates that a timer can trigger a new view
    /// change at any time, including if it didn't get a response." So this
    /// fires even mid-`ViewChange` or mid-`StateTransfer`, pre-empting
    /// either.
    ///
    /// The spec's `aux_svc < StartViewOnTimerLimit` guard is a state-space
    /// limiter for TLC, not a protocol rule, and has no counterpart. The
    /// caller supplies the actual timeout.
    pub fn on_timer_start_view_change(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
    ) -> bool {
        if self.is_normal_primary() {
            return false;
        }
        self.enter_view_change(self.view_number + 1);
        self.broadcast_svc(transport);
        self.run_to_quiescence(transport);
        true
    }

    /// `ReceiveHigherSVC` and `ReceiveMatchingSVC`.
    ///
    /// The higher branch credits `m.source` into `svc_received`: the spec
    /// sets `rep_view_number' = m.view_number` and then
    /// `DiscardAndBroadcast`s `m`, so afterwards `m` satisfies every
    /// conjunct of `SendDVC`'s query — `m.view_number = View(r)` (just
    /// assigned), `m.dest = r` (required by `ReceivableMsg`), and
    /// `messages[m] = 0` (just discarded). Under jump mode that alignment
    /// holds *always*; `vsr-view-change` does the same thing but must
    /// test for it, since increment mode only lands on `m.view_number`
    /// when the sender was exactly one view ahead.
    fn try_start_view_change(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        m: &StartViewChangeMsg,
    ) -> Delivery {
        if m.view_number > self.view_number {
            // --- ReceiveHigherSVC (no status guard) ---
            self.enter_view_change(m.view_number);
            self.svc_received.insert(m.source);
            self.broadcast_svc(transport);
            return Delivery::Consumed;
        }
        if m.view_number == self.view_number && self.status == Status::ViewChange {
            // --- ReceiveMatchingSVC ---
            self.svc_received.insert(m.source);
            return Delivery::Consumed;
        }
        Delivery::Retained { fired: false }
    }

    /// `SendDVC`.
    ///
    /// Exposed as an explicit single-action step, exactly as the spec's
    /// `Next` presents it, and deliberately *not* invoked from the
    /// `StartViewChange` handler: `SendDVC` is its own disjunct with its
    /// own state between it and `ReceiveMatchingSVC`, which a generated
    /// test path names as its own step. [`Self::run_to_quiescence`] is
    /// where a production caller gets eager firing back.
    ///
    /// When this replica is itself the primary of the view, the spec uses
    /// `SendAsReceived` — inserting the DVC with a delivery count of `0`,
    /// i.e. already delivered — so it counts toward `SendSV` immediately
    /// without a network round trip. Here that is a direct local record.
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
            // Part of the single `SendDVC` action; `SendSV` is a separate
            // disjunct and is not fired here.
            self.recv_dvc.insert(msg.source, msg);
        } else {
            transport.send(primary, Message::DoViewChange(msg));
        }
        true
    }

    /// `ValidDvc(r, m)` — **exact** view equality, unlike
    /// `vsr-view-change`'s `>=`.
    fn valid_dvcs(&self) -> impl Iterator<Item = &DoViewChangeMsg<Op>> {
        let view_number = self.view_number;
        self.recv_dvc
            .values()
            .filter(move |m| m.view_number == view_number)
    }

    /// `ReceiveHigherDVC` and `ReceiveMatchingDVC`.
    ///
    /// Two differences from `vsr-view-change`'s counterpart, both from the
    /// spec text: the higher branch jumps to `m.view_number` rather than
    /// incrementing; and the matching branch requires `rep_status[r] =
    /// ViewChange`, a guard `VR_INC_RESEND.tla`'s version lacks.
    fn try_do_view_change(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        m: &DoViewChangeMsg<Op>,
    ) -> Delivery {
        if m.view_number > self.view_number {
            // --- ReceiveHigherDVC (no status guard) ---
            self.enter_view_change(m.view_number);
            self.recv_dvc.insert(m.source, m.clone());
            self.broadcast_svc(transport);
            return Delivery::Consumed;
        }
        if m.view_number == self.view_number && self.status == Status::ViewChange {
            // --- ReceiveMatchingDVC ---
            self.recv_dvc.insert(m.source, m.clone());
            return Delivery::Consumed;
        }
        Delivery::Retained { fired: false }
    }

    /// `HighestLog(r)`, `HighestOpNumber(r)`, `HighestCommitNumber(r)`.
    ///
    /// There is no `HighestViewNumber` in this spec: `ValidDvc`'s exact
    /// match already guarantees every counted DVC carries `View(r)`, so
    /// `SendSV` leaves `rep_view_number` `UNCHANGED`.
    ///
    /// The spec selects each extremum with `CHOOSE`, which is undefined if
    /// no unique maximum exists; `max_by_key` is total and deterministic
    /// regardless, breaking ties by `recv_dvc`'s ordered iteration (highest
    /// source id wins) — a `BTreeMap` precisely so the tie-break is
    /// reproducible across runs. Strictly more defensive, never less
    /// faithful.
    fn compute_sv_state(&self) -> Option<(Vec<LogEntry<Op>>, OpNumber, CommitNumber)> {
        let best = self
            .valid_dvcs()
            .max_by_key(|m| (m.last_normal_vn, m.op_number))?;
        let new_log = best.log.clone();
        let new_op = new_log.len() as OpNumber;
        let new_commit = self.valid_dvcs().map(|m| m.commit_number).max()?;
        Some((new_log, new_op, new_commit))
    }

    /// `SendSV`.
    ///
    /// `rep_view_number` is `UNCHANGED` and `rep_last_normal_view'` is set
    /// to `View(r)`, the current view — contrast `vsr-view-change`'s
    /// version, which recomputes both from the DVC set.
    ///
    /// Note `HighestOpNumber` is derived from the chosen log's length, not
    /// from that DVC's `op_number` field.
    pub fn step_send_sv(&mut self, transport: &mut impl Transport<Message<Op>>) -> bool {
        if self.status != Status::ViewChange || self.sent_sv {
            return false;
        }
        if (self.valid_dvcs().count() as u32) < self.majority() {
            return false;
        }
        let Some((new_log, new_op, new_commit)) = self.compute_sv_state() else {
            return false;
        };

        self.status = Status::Normal;
        self.log = new_log.clone();
        self.op_number = new_op;
        self.peer_op_number.clear();
        self.commit_number = new_commit;
        self.sent_sv = true;
        self.last_normal_view = self.view_number;

        let view_number = self.view_number;
        let source = self.id;
        self.broadcast(transport, move |_dest| {
            Message::StartView(StartViewMsg {
                view_number,
                log: new_log.clone(),
                op_number: new_op,
                commit_number: new_commit,
                source,
            })
        });
        true
    }

    /// `ReceiveSV`.
    ///
    /// Guard: `(m.view_number = View(r) /\ rep_status[r] = ViewChange) \/
    /// m.view_number > View(r)` — narrower on the equal case and
    /// unconditional on the higher case, where
    /// `VR_INC_RESEND.tla` simply used `m.view_number >= View(r)`. The
    /// practical consequence of the second disjunct having no status guard
    /// is that a higher-view `StartView` pre-empts an in-flight
    /// `StateTransfer`, just as `TimerSendSVC` can.
    ///
    /// The `PrepareOk` reply is conditioned on `rep_commit_number[r] <
    /// m.op_number` read **before** the assignments (TLA+ right-hand sides
    /// are unprimed), hence the saved `old_commit_number`.
    fn try_start_view(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        m: &StartViewMsg<Op>,
    ) -> Delivery {
        let enabled = (m.view_number == self.view_number && self.status == Status::ViewChange)
            || m.view_number > self.view_number;
        if !enabled {
            return Delivery::Retained { fired: false };
        }
        let old_commit_number = self.commit_number;

        self.status = Status::Normal;
        self.view_number = m.view_number;
        self.log = m.log.clone();
        self.op_number = m.op_number;
        self.commit_number = m.commit_number;
        self.last_normal_view = m.view_number;
        self.sent_dvc = false;
        self.sent_sv = false;
        self.svc_received.clear();
        self.recv_dvc.clear();

        if old_commit_number < m.op_number {
            transport.send(
                primary_for_view(m.view_number, self.replica_count),
                Message::PrepareOk(PrepareOkMsg {
                    view_number: m.view_number,
                    op_number: m.op_number,
                    source: self.id,
                }),
            );
        }
        Delivery::Consumed
    }

    // ==================================================================
    // Delivery, deferral, and retry
    // ==================================================================

    /// Offers one message to every applicable receive action, exactly as
    /// the model checker would offer a bag entry to every action whose
    /// guard mentions that message type.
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
            Message::GetState(m) => self.try_get_state(transport, m),
            Message::NewState(m) => self.try_new_state(m),
        }
    }

    /// Whether a retained message could ever become enabled again, given
    /// that `view_number` is monotonically non-decreasing. Only the three
    /// types argued in the module doc are deferrable at all; for the other
    /// four, "retained" already implies "dead forever".
    fn is_deferrable(&self, msg: &Message<Op>) -> bool {
        match msg {
            // ReceivePrepareMsg needs `=`, SendGetState needs `>`.
            Message::Prepare(m) => m.view_number >= self.view_number,
            // ReceiveGetState needs `View(r) = m.view_number`.
            Message::GetState(m) => m.view_number >= self.view_number,
            // ReceiveNewState needs `m.view_number > View(r)`.
            Message::NewState(m) => m.view_number > self.view_number,
            Message::PrepareOk(_)
            | Message::StartViewChange(_)
            | Message::DoViewChange(_)
            | Message::StartView(_) => false,
        }
    }

    /// Drops deferred messages that monotonicity has made permanently
    /// unenabled. This is a soundness-preserving prune, not a retention
    /// policy: each dropped message provably satisfies no guard in any
    /// reachable future state.
    fn prune_deferred(&mut self) {
        let view_number = self.view_number;
        let status = self.status;
        self.deferred.retain(|msg| match msg {
            Message::Prepare(m) => m.view_number >= view_number,
            Message::GetState(m) => m.view_number >= view_number,
            Message::NewState(m) => m.view_number > view_number,
            _ => {
                debug_assert!(false, "non-deferrable message was deferred");
                let _ = status;
                false
            }
        });
    }

    /// Re-offers deferred messages, firing **at most one** action, and
    /// reports whether one fired. The single-step form: a deferred message
    /// becoming deliverable *is* an ordinary receive action in the spec,
    /// so it must be its own step and its own state. `SendGetState` counts
    /// as fired even though it does not consume its trigger.
    pub fn step_retry_deferred(&mut self, transport: &mut impl Transport<Message<Op>>) -> bool {
        self.prune_deferred();
        for i in 0..self.deferred.len() {
            let msg = self.deferred[i].clone();
            match self.try_deliver(transport, &msg) {
                Delivery::Consumed => {
                    self.deferred.remove(i);
                    return true;
                }
                Delivery::Retained { fired: true } => return true,
                Delivery::Retained { fired: false } => {}
            }
        }
        false
    }

    /// Offers one message to the state machine, firing **at most one**
    /// action; retains it if none was enabled and [`Self::is_deferrable`]
    /// shows it could still become enabled. Returns whether an action
    /// fired — `SendGetState` counts, since it changes state even though
    /// it leaves its trigger in the bag.
    ///
    /// This is the replay entry point: exactly one disjunct of `Next`, so
    /// one generated path step maps to one call. Production callers want
    /// [`Self::handle_message`].
    pub fn step_deliver(
        &mut self,
        transport: &mut impl Transport<Message<Op>>,
        msg: Message<Op>,
    ) -> bool {
        match self.try_deliver(transport, &msg) {
            Delivery::Consumed => true,
            Delivery::Retained { fired } => {
                if self.is_deferrable(&msg) {
                    self.deferred.push(msg);
                }
                fired
            }
        }
    }

    /// Fires every locally-enabled step repeatedly until none is: the "run
    /// to local quiescence" behavior a production caller wants, and where
    /// the eagerness removed from the message handlers now lives. Replay
    /// uses the `step_*` methods instead, one at a time.
    ///
    /// `ExecuteOp` is excluded, as in the spec it is not a consequence of
    /// receiving anything; callers drive [`Self::advance_commit`].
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
    /// every message-driven action in `Next`, then runs the resulting
    /// local steps to quiescence.
    ///
    /// `TimerSendSVC` ([`Self::on_timer_start_view_change`]) and
    /// `ExecuteOp` ([`Self::advance_commit`]) are excluded, as neither has
    /// a `\E m \in DOMAIN messages` in its guard — they are driven by the
    /// caller's timer and poll loop.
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
    /// pick which retained message a path step refers to.
    pub fn deferred(&self) -> &[Message<Op>] {
        &self.deferred
    }

    /// Number of messages currently retained as undelivered.
    pub fn deferred_len(&self) -> usize {
        self.deferred.len()
    }
}
