//! Executes a recovered `VR_STATE_TRANSFER.tla` path against the
//! implementation and compares the full TLA+ state after every action.
//!
//! Read [`crate::view_change::driver`] first for the shape of the thing —
//! a `World` holding the replicas and the message bag, an abstraction
//! function rendering it back into the spec's vocabulary, and a comparison
//! after every step. This module is the same idea for the other spec, and
//! differs in three ways.
//!
//! # 1. Eleven variables, not thirteen
//!
//! `VR_STATE_TRANSFER.tla` has fifteen variables to `VR_INC_RESEND.tla`'s
//! seventeen: no `rep_sent_svc` and no `rep_recv_dvc`, since `SendSV` here
//! counts already-delivered `DoViewChange`s straight out of the bag
//! instead of tracking them in a variable. Nine `rep_*` plus `messages`
//! and `replicas` are compared; the four `aux_*` / `no_progress*` are
//! checker scaffolding, as before.
//!
//! # 2. The abstraction is exact
//!
//! This spec's `LogEntryType == [operation: Values]` — one field. The
//! view-change target has to project away a `client_id` and a
//! `request_number` its port carries but the spec cannot express, which
//! blinds the oracle to any bug confined to those two fields. Here there
//! is nothing to project: every field the port stores in a log entry is
//! compared.
//!
//! # 3. `AnyDest`, the one place the two models genuinely disagree
//!
//! The spec asks one unnamed replica for state:
//!
//! ```tla
//! SendGetState ==
//!     ...
//!     /\ SendOnce([type |-> GetStateMsg, ..., dest |-> AnyDest, source |-> r])
//! ```
//!
//! One bag entry, at count 1, which whichever non-sender the checker
//! chooses may claim. The spec says outright that this is a modelling
//! device: *"a trick to avoid the need for resends (and thus much longer
//! histories) when a subset of other replicas are unavailable"*. A
//! point-to-point transport has no "leave it unaddressed" primitive, so
//! the port broadcasts an identical `GetStateMsg` to every peer — which is
//! what the spec's own comment says the alternative is.
//!
//! Compared naively, `messages` would diverge the moment state transfer
//! starts: one bag entry against `ReplicaCount - 1`. The driver is where
//! that gets reconciled, because this is exactly the kind of thing an
//! abstraction function is for. [`World::send`] keys a `GetState` to a
//! record with `dest |-> AnyDest` and inserts it **only if absent**, which
//! is `SendOnce`'s semantics and collapses the broadcast copies into the
//! spec's single entry.
//!
//! One consequence is worth stating, because it removes a worry the port's
//! own documentation raises: since the driver delivers that single
//! `GetState` to exactly the replica the path names, only one `NewState`
//! is ever produced during a replay. The "extra replies" the port's
//! broadcast could generate in a real deployment never materialise here,
//! so `messages` stays comparable for the whole run and the oracle is not
//! weakened anywhere.

use std::collections::BTreeMap;
use std::fmt;

use vsr_state_transfer::message::Message;
use vsr_state_transfer::transport::RecordingTransport;
use vsr_state_transfer::types::{primary_for_view, ReplicaId, Status};
use vsr_state_transfer::Replica;

use crate::graph::{Graph, TestPath};
use crate::state_transfer::action::{Op, SpecAction};
use crate::tla::{TlaState, TlaValue};

/// The variables compared against TLC.
pub const COMPARED_VARS: &[&str] = &[
    "messages",
    "rep_commit_number",
    "rep_last_normal_view",
    "rep_log",
    "rep_op_number",
    "rep_peer_op_number",
    "rep_sent_dvc",
    "rep_sent_sv",
    "rep_status",
    "rep_view_number",
    "replicas",
];

/// The whole cluster plus the message bag.
pub struct World {
    pub replicas: BTreeMap<ReplicaId, Replica<Op>>,
    pub bag: BTreeMap<TlaValue, i64>,
    replica_count: u32,
}

impl World {
    pub fn new(replica_count: u32) -> World {
        let mut replicas = BTreeMap::new();
        for id in 1..=replica_count {
            let peers: Vec<ReplicaId> = (1..=replica_count).filter(|&p| p != id).collect();
            replicas.insert(id, Replica::new(id, replica_count, peers));
        }
        World {
            replicas,
            bag: BTreeMap::new(),
            replica_count,
        }
    }

    /// `Send` / `Broadcast`, with the `AnyDest` fold for `GetState`.
    ///
    /// A `GetState` keys to one `dest |-> AnyDest` entry and is inserted
    /// only if absent, matching `SendOnce`; the port's `ReplicaCount - 1`
    /// broadcast copies therefore collapse to the spec's single entry.
    /// Everything else increments its own per-destination key, since in
    /// the spec `dest` is part of a message's identity as a bag key.
    fn send(&mut self, to: ReplicaId, msg: &Message<Op>) {
        if matches!(msg, Message::GetState(_)) {
            self.bag.entry(message_to_tla(msg, to)).or_insert(1);
            return;
        }
        *self.bag.entry(message_to_tla(msg, to)).or_insert(0) += 1;
    }

    /// `SendAsReceived`: the key appears at count 0, sent and delivered in
    /// one step. `SendDVC` does this when the replica is the primary of its
    /// own view.
    fn send_as_received(&mut self, to: ReplicaId, msg: &Message<Op>) {
        self.bag.entry(message_to_tla(msg, to)).or_insert(0);
    }

    /// `Discard`: decrements, leaving the key in the domain.
    fn discard(&mut self, to: ReplicaId, msg: &Message<Op>) -> Result<(), Divergence> {
        let key = message_to_tla(msg, to);
        match self.bag.get_mut(&key) {
            Some(count) if *count > 0 => {
                *count -= 1;
                Ok(())
            }
            Some(_) => Err(Divergence::MessageNotPending { message: key }),
            None => Err(Divergence::MessageNotInBag { message: key }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Divergence {
    ActionNotEnabled {
        action: String,
    },
    MessageNotInBag {
        message: TlaValue,
    },
    MessageNotPending {
        message: TlaValue,
    },
    StateMismatch {
        var: String,
        expected: String,
        actual: String,
    },
    Unrecoverable {
        reason: String,
    },
}

impl fmt::Display for Divergence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Divergence::ActionNotEnabled { action } => {
                write!(
                    f,
                    "the spec fires {action} here, but the implementation's guard rejects it"
                )
            }
            Divergence::MessageNotInBag { message } => {
                write!(
                    f,
                    "path consumes a message the implementation never sent: {message}"
                )
            }
            Divergence::MessageNotPending { message } => {
                write!(f, "path consumes an already-delivered message: {message}")
            }
            Divergence::StateMismatch {
                var,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "{var} diverged\n    spec: {expected}\n    impl: {actual}"
                )
            }
            Divergence::Unrecoverable { reason } => write!(f, "{reason}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub path: usize,
    pub step: usize,
    pub action: String,
    pub divergence: Divergence,
    pub history: Vec<String>,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "path {} step {} ({}): {}",
            self.path, self.step, self.action, self.divergence
        )?;
        writeln!(f, "  leading sequence:")?;
        for (i, a) in self.history.iter().enumerate() {
            writeln!(f, "    {i:>3}. {a}")?;
        }
        Ok(())
    }
}

pub struct Replay {
    pub world: World,
    history: Vec<String>,
}

impl Replay {
    pub fn new(replica_count: u32) -> Replay {
        Replay {
            world: World::new(replica_count),
            history: Vec::new(),
        }
    }

    pub fn step(&mut self, action: &SpecAction, expected: &TlaState) -> Result<(), Divergence> {
        self.execute(action)?;
        self.history.push(action.to_string());
        self.compare(expected)
    }

    fn execute(&mut self, action: &SpecAction) -> Result<(), Divergence> {
        let id = action.replica();
        let mut transport: RecordingTransport<Message<Op>> = RecordingTransport::new();
        let replica = self
            .world
            .replicas
            .get_mut(&id)
            .expect("path names a replica outside 1..=ReplicaCount");

        let fired = match action {
            // This spec's log entries carry no client id or request number,
            // so `on_client_request` takes only the operation — there is no
            // de-duplication key to supply, and the port deliberately adds
            // none (see its `on_client_request` doc).
            SpecAction::ReceiveClientRequest { operation, .. } => {
                replica.on_client_request(&mut transport, operation.clone())
            }
            SpecAction::ExecuteOp { .. } => replica.step_execute_op().is_some(),
            SpecAction::TimerSendSVC { .. } => replica.on_timer_start_view_change(&mut transport),
            SpecAction::SendDVC { .. } => replica.step_send_dvc(&mut transport),
            SpecAction::SendSV { .. } => replica.step_send_sv(&mut transport),
            // `SendGetState` is the only action that fires without
            // discarding its trigger, so the trigger is offered but the bag
            // is not decremented — which is exactly what makes the
            // operation that motivated the transfer survive to be delivered
            // again once `ReceiveNewState` has closed the gap.
            SpecAction::SendGetState { trigger, .. } => {
                let before = replica.status;
                replica.step_deliver(&mut transport, Message::Prepare(trigger.clone()));
                replica.status == Status::StateTransfer && before != Status::StateTransfer
            }
            other => {
                let msg = other
                    .consumed()
                    .expect("every remaining action is a receive");
                self.world.discard(id, &msg)?;
                let replica = self.world.replicas.get_mut(&id).unwrap();
                replica.step_deliver(&mut transport, msg)
            }
        };

        if !fired {
            return Err(Divergence::ActionNotEnabled {
                action: action.to_string(),
            });
        }

        for (to, msg) in std::mem::take(&mut transport.sent) {
            self.world.send(to, &msg);
        }
        // `SendDVC` at the primary of its own view uses `SendAsReceived`;
        // the port models that as a local record with no transport send, so
        // the bag entry is added here.
        if let SpecAction::SendDVC { replica: r } = action {
            let rep = &self.world.replicas[r];
            if primary_for_view(rep.view_number, self.world.replica_count) == *r {
                self.world
                    .send_as_received(*r, &Message::DoViewChange(dvc_of(rep)));
            }
        }
        Ok(())
    }

    fn compare(&self, expected: &TlaState) -> Result<(), Divergence> {
        let actual = abstract_state(&self.world);
        for var in COMPARED_VARS {
            let want = expected.get(var);
            let got = actual.get(var);
            if want != got {
                return Err(Divergence::StateMismatch {
                    var: (*var).to_string(),
                    expected: want
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "<absent>".into()),
                    actual: got
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "<absent>".into()),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub enum Outcome {
    Passed { steps: usize },
    Failed(Box<Failure>),
}

pub fn run_path(graph: &Graph, path: &TestPath, replica_count: u32) -> Outcome {
    let mut replay = Replay::new(replica_count);
    let mut prev = &path.start;

    let initial = graph.state(prev).expect("loader validated every id");
    if let Err(divergence) = replay.compare(initial) {
        return Outcome::Failed(Box::new(Failure {
            path: path.index,
            step: 0,
            action: "<initial state>".into(),
            divergence,
            history: Vec::new(),
        }));
    }

    for (i, step) in path.steps.iter().enumerate() {
        let before = graph.state(prev).unwrap();
        let after = graph.state(&step.to).unwrap();
        let action = match crate::state_transfer::action::recover(&step.action, before, after) {
            Ok(a) => a,
            Err(e) => {
                return Outcome::Failed(Box::new(Failure {
                    path: path.index,
                    step: i + 1,
                    action: step.action.clone(),
                    divergence: Divergence::Unrecoverable { reason: e.reason },
                    history: replay.history.clone(),
                }))
            }
        };
        if let Err(divergence) = replay.step(&action, after) {
            return Outcome::Failed(Box::new(Failure {
                path: path.index,
                step: i + 1,
                action: action.to_string(),
                divergence,
                history: replay.history.clone(),
            }));
        }
        prev = &step.to;
    }
    Outcome::Passed {
        steps: path.steps.len(),
    }
}

// ----------------------------------------------------------------------
// Abstraction function
// ----------------------------------------------------------------------

/// Renders the implementation's state in the spec's vocabulary.
///
/// Unlike the view-change target, nothing is projected away: this spec's
/// log entry is `[operation]` alone, so every field the port stores is
/// compared.
pub fn abstract_state(world: &World) -> TlaState {
    let n = world.replica_count;
    let per_replica = |f: &dyn Fn(&Replica<Op>) -> TlaValue| -> TlaValue {
        TlaValue::Tuple((1..=n).map(|id| f(&world.replicas[&id])).collect())
    };

    let mut vars = BTreeMap::new();
    vars.insert("replicas".into(), TlaValue::Range(1, n as i64));
    vars.insert(
        "rep_status".into(),
        per_replica(&|r| {
            TlaValue::Name(
                match r.status {
                    Status::Normal => "Normal",
                    Status::ViewChange => "ViewChange",
                    Status::StateTransfer => "StateTransfer",
                }
                .into(),
            )
        }),
    );
    vars.insert(
        "rep_view_number".into(),
        per_replica(&|r| TlaValue::Int(r.view_number as i64)),
    );
    vars.insert(
        "rep_op_number".into(),
        per_replica(&|r| TlaValue::Int(r.op_number as i64)),
    );
    vars.insert(
        "rep_commit_number".into(),
        per_replica(&|r| TlaValue::Int(r.commit_number as i64)),
    );
    vars.insert(
        "rep_last_normal_view".into(),
        per_replica(&|r| TlaValue::Int(r.last_normal_view as i64)),
    );
    vars.insert("rep_log".into(), per_replica(&|r| log_to_tla(&r.log)));
    vars.insert("rep_sent_dvc".into(), per_replica(&|r| boolean(r.sent_dvc)));
    vars.insert("rep_sent_sv".into(), per_replica(&|r| boolean(r.sent_sv)));
    // A total function over all replicas in the spec, including r itself;
    // the port omits that self-entry because it is provably never written.
    vars.insert(
        "rep_peer_op_number".into(),
        per_replica(&|r| {
            TlaValue::Tuple(
                (1..=n)
                    .map(|peer| {
                        TlaValue::Int(r.peer_op_number.get(&peer).copied().unwrap_or(0) as i64)
                    })
                    .collect(),
            )
        }),
    );
    vars.insert(
        "messages".into(),
        if world.bag.is_empty() {
            TlaValue::Tuple(vec![])
        } else {
            TlaValue::Function(
                world
                    .bag
                    .iter()
                    .map(|(k, v)| (k.clone(), TlaValue::Int(*v)))
                    .collect(),
            )
        },
    );
    TlaState { vars }
}

/// The `DoViewChange` `SendDVC` builds, reconstructed from the replica's
/// own state. Used only for the self-addressed case, where the spec's
/// `SendAsReceived` puts the message in the bag at count 0 and the port
/// records it locally with no transport send for the driver to observe.
fn dvc_of(r: &Replica<Op>) -> vsr_state_transfer::message::DoViewChangeMsg<Op> {
    vsr_state_transfer::message::DoViewChangeMsg {
        view_number: r.view_number,
        log: r.log.clone(),
        last_normal_vn: r.last_normal_view,
        op_number: r.op_number,
        commit_number: r.commit_number,
        source: r.id,
    }
}

fn boolean(b: bool) -> TlaValue {
    TlaValue::Name(if b { "TRUE" } else { "FALSE" }.into())
}

fn log_entry_to_tla(e: &vsr_state_transfer::LogEntry<Op>) -> TlaValue {
    let mut fields = BTreeMap::new();
    fields.insert("operation".into(), TlaValue::Name(e.operation.clone()));
    TlaValue::Record(fields)
}

/// A sequence, as `rep_log` and the logs inside `DoViewChange` /
/// `StartView` are.
fn log_to_tla(log: &[vsr_state_transfer::LogEntry<Op>]) -> TlaValue {
    TlaValue::Tuple(log.iter().map(log_entry_to_tla).collect())
}

/// `NewState`'s log is not a sequence: the spec builds it as
///
/// ```tla
/// log |-> [on \in m.op_number+1..rep_op_number[r] |-> rep_log[r][on]]
/// ```
///
/// so its domain starts at `first_op`. TLC prints that as a sequence only
/// when `first_op = 1`, and as an explicit function otherwise, and the
/// rendering has to match or the bag comparison fails on a formatting
/// difference rather than a real one.
fn offset_log_to_tla(log: &[vsr_state_transfer::LogEntry<Op>], first_op: u64) -> TlaValue {
    if first_op == 1 {
        return log_to_tla(log);
    }
    TlaValue::Function(
        log.iter()
            .enumerate()
            .map(|(i, e)| {
                (
                    TlaValue::Int(first_op as i64 + i as i64),
                    log_entry_to_tla(e),
                )
            })
            .collect(),
    )
}

/// Renders one message as the spec's bag key, re-attaching the `dest` the
/// port drops. `GetState` gets `AnyDest` rather than a concrete replica —
/// see the module doc.
pub fn message_to_tla(msg: &Message<Op>, dest: ReplicaId) -> TlaValue {
    let mut f = BTreeMap::new();
    let mut put = |k: &str, v: TlaValue| {
        f.insert(k.to_string(), v);
    };
    put("source", TlaValue::Int(msg.source() as i64));
    put("view_number", TlaValue::Int(msg.view_number() as i64));
    put(
        "dest",
        if matches!(msg, Message::GetState(_)) {
            TlaValue::Name("AnyDest".into())
        } else {
            TlaValue::Int(dest as i64)
        },
    );
    match msg {
        Message::Prepare(m) => {
            put("type", TlaValue::Name("PrepareMsg".into()));
            put("message", log_entry_to_tla(&m.message));
            put("op_number", TlaValue::Int(m.op_number as i64));
            put("commit_number", TlaValue::Int(m.commit_number as i64));
        }
        Message::PrepareOk(m) => {
            put("type", TlaValue::Name("PrepareOkMsg".into()));
            put("op_number", TlaValue::Int(m.op_number as i64));
        }
        Message::StartViewChange(_) => {
            put("type", TlaValue::Name("StartViewChangeMsg".into()));
        }
        Message::DoViewChange(m) => {
            put("type", TlaValue::Name("DoViewChangeMsg".into()));
            put("log", log_to_tla(&m.log));
            put("last_normal_vn", TlaValue::Int(m.last_normal_vn as i64));
            put("op_number", TlaValue::Int(m.op_number as i64));
            put("commit_number", TlaValue::Int(m.commit_number as i64));
        }
        Message::StartView(m) => {
            put("type", TlaValue::Name("StartViewMsg".into()));
            put("log", log_to_tla(&m.log));
            put("op_number", TlaValue::Int(m.op_number as i64));
            put("commit_number", TlaValue::Int(m.commit_number as i64));
        }
        Message::GetState(m) => {
            put("type", TlaValue::Name("GetStateMsg".into()));
            put("op_number", TlaValue::Int(m.op_number as i64));
        }
        Message::NewState(m) => {
            put("type", TlaValue::Name("NewStateMsg".into()));
            put("log", offset_log_to_tla(&m.log, m.first_op));
            put("first_op", TlaValue::Int(m.first_op as i64));
            put("op_number", TlaValue::Int(m.op_number as i64));
            put("commit_number", TlaValue::Int(m.commit_number as i64));
        }
    }
    TlaValue::Record(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tla::parse_state;
    use vsr_state_transfer::message::GetStateMsg;

    const INIT: &str = "/\\ rep_sent_dvc = <<FALSE, FALSE, FALSE>>\\n/\\ replicas = 1..3\\n\
        /\\ rep_last_normal_view = <<1, 1, 1>>\\n\
        /\\ rep_peer_op_number = <<<<0, 0, 0>>, <<0, 0, 0>>, <<0, 0, 0>>>>\\n\
        /\\ rep_status = <<Normal, Normal, Normal>>\\n/\\ rep_commit_number = <<0, 0, 0>>\\n\
        /\\ rep_log = <<<<>>, <<>>, <<>>>>\\n/\\ rep_op_number = <<0, 0, 0>>\\n\
        /\\ rep_sent_sv = <<FALSE, FALSE, FALSE>>\\n/\\ rep_view_number = <<1, 1, 1>>\\n\
        /\\ messages = <<>>";

    #[test]
    fn a_fresh_world_matches_the_specs_initial_state() {
        let actual = abstract_state(&World::new(3));
        let expected = parse_state(INIT).unwrap();
        for var in COMPARED_VARS {
            assert_eq!(actual.get(var), expected.get(var), "{var} differs at Init");
        }
    }

    /// The `AnyDest` fold: the port broadcasts a `GetState` to every peer,
    /// the spec sends one unaddressed copy, and the bag must show the
    /// spec's single entry at count 1.
    #[test]
    fn broadcast_get_state_copies_fold_into_one_anydest_entry() {
        let mut world = World::new(3);
        let msg = Message::GetState(GetStateMsg {
            view_number: 2,
            op_number: 1,
            source: 3,
        });
        world.send(1, &msg);
        world.send(2, &msg);
        assert_eq!(world.bag.len(), 1, "one AnyDest entry, not one per peer");
        assert_eq!(
            *world.bag.values().next().unwrap(),
            1,
            "SendOnce, not incremented"
        );
        let (key, _) = world.bag.iter().next().unwrap();
        assert_eq!(key.field("dest").unwrap().as_name(), Some("AnyDest"));
    }

    /// Every other message keeps a per-destination key, because in the
    /// spec `dest` is part of a bag key's identity.
    #[test]
    fn other_broadcast_copies_stay_distinct() {
        let mut world = World::new(3);
        let msg = Message::StartViewChange(vsr_state_transfer::message::StartViewChangeMsg {
            view_number: 2,
            source: 2,
        });
        world.send(1, &msg);
        world.send(3, &msg);
        assert_eq!(world.bag.len(), 2);
    }

    /// `NewState`'s log renders as an offset function when the transfer
    /// does not start at op 1, matching how TLC prints it.
    #[test]
    fn new_state_log_renders_with_its_real_domain() {
        let entries = vec![
            vsr_state_transfer::LogEntry {
                operation: "v1".to_string(),
            },
            vsr_state_transfer::LogEntry {
                operation: "v2".to_string(),
            },
        ];
        assert!(matches!(
            offset_log_to_tla(&entries, 3),
            TlaValue::Function(_)
        ));
        assert!(matches!(offset_log_to_tla(&entries, 1), TlaValue::Tuple(_)));
        assert_eq!(
            offset_log_to_tla(&entries, 3).to_string(),
            "(3 :> [operation |-> v1] @@ 4 :> [operation |-> v2])"
        );
    }
}
