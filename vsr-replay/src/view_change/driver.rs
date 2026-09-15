//! Executes a recovered path against the implementation and compares the
//! full TLA+ state after every action.
//!
//! # The oracle
//!
//! Mocket compares only the fields a developer annotated with
//! `@MocketVariable`, because that is all its bytecode instrumentation can
//! see. We are not instrumenting anything: the replicas are in-process
//! values whose state we can read in full, and TLC's dot label carries
//! every variable (the `VIEW` statement narrows fingerprinting, not the
//! dump). So [`abstract_state`] renders the whole world back into a
//! [`TlaState`] and [`Replay::step`] compares it against TLC's, naming the
//! variable and replica that diverged.
//!
//! Thirteen of the spec's seventeen variables are compared: all eleven
//! `rep_*`, plus `messages` and `replicas`. The four left out — `aux_svc`,
//! `aux_client_acked`, `no_progress`, `no_progress_ctr` — are the ones both
//! `MAPPING.md` files already identify as model-checking scaffolding with
//! no implementation counterpart: two state-space limiters and a liveness
//! control variable. Nothing that describes the protocol is skipped.
//!
//! # The bag lives here, not in the replica
//!
//! The spec's `messages` is one global map from message to pending
//! delivery count, and it is load-bearing in ways a point-to-point
//! transport is not: `Discard` decrements rather than removes, `SendDVC`
//! counts the zero-count entries, and a message no action is enabled for
//! stays available indefinitely. [`World`] therefore keeps that bag
//! directly, keyed by each message's TLA+ rendering so the comparison
//! against TLC's `messages` is an ordinary value equality.
//!
//! This makes the replicas' own `deferred` buffers unused during replay,
//! which is correct rather than redundant: retention is a property of the
//! network model, and in replay the driver *is* the network. A replica's
//! `deferred` is what a real deployment needs when there is no driver. If a
//! path says an action fires and the replica declines it, that shows up as
//! [`Divergence::ActionNotEnabled`] — which is how a dropped-message bug
//! surfaces here.

use std::collections::BTreeMap;
use std::fmt;

use vsr_view_change::message::Message;
use vsr_view_change::transport::RecordingTransport;
use vsr_view_change::types::{primary_for_view, ReplicaId, Status};
use vsr_view_change::Replica;

use crate::graph::{Graph, TestPath};
use crate::tla::{TlaState, TlaValue};
use crate::view_change::action::{Op, SpecAction, NIL_CLIENT_ID};

/// The variables compared against TLC. See the module doc for why the four
/// `aux_*` / `no_progress*` variables are absent.
pub const COMPARED_VARS: &[&str] = &[
    "messages",
    "rep_commit_number",
    "rep_last_normal_view",
    "rep_log",
    "rep_op_number",
    "rep_peer_op_number",
    "rep_recv_dvc",
    "rep_sent_dvc",
    "rep_sent_sv",
    "rep_sent_svc",
    "rep_status",
    "rep_view_number",
    "replicas",
];

/// The whole cluster plus the message bag: the implementation-side
/// counterpart of the spec's global state.
pub struct World {
    pub replicas: BTreeMap<ReplicaId, Replica<Op>>,
    /// message record (including `dest`) -> pending delivery count.
    pub bag: BTreeMap<TlaValue, i64>,
    replica_count: u32,
}

impl World {
    /// `Init`.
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

    /// `Send` / `Broadcast`: increments the message's pending count,
    /// inserting it at 1 if absent.
    fn send(&mut self, to: ReplicaId, msg: &Message<Op>) {
        *self.bag.entry(message_to_tla(msg, to)).or_insert(0) += 1;
    }

    /// `SendAsReceived`: adds the key at count 0 — sent and delivered in one
    /// step, which is what `SendDVC` does when the replica is the primary of
    /// its own view.
    fn send_as_received(&mut self, to: ReplicaId, msg: &Message<Op>) {
        self.bag.entry(message_to_tla(msg, to)).or_insert(0);
    }

    /// `Discard`: decrements the message's pending count, leaving the key in
    /// the domain.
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

/// What went wrong at one step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Divergence {
    /// The path says this action fires; the implementation's guard says it
    /// is not enabled. Mocket calls this a missing action, and reaches it by
    /// timing out; here it is immediate and exact.
    ActionNotEnabled { action: String },
    /// The path consumes a message the implementation's bag never holds.
    /// Usually means an earlier send was missing or malformed.
    MessageNotInBag { message: TlaValue },
    /// The message is in the bag but already delivered (count 0).
    MessageNotPending { message: TlaValue },
    /// The implementation's state does not match TLC's after the action.
    StateMismatch {
        var: String,
        expected: String,
        actual: String,
    },
    /// The action's parameters could not be recovered from the state diff.
    Unrecoverable { reason: String },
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
            } => write!(
                f,
                "{var} diverged\n    spec: {expected}\n    impl: {actual}"
            ),
            Divergence::Unrecoverable { reason } => write!(f, "{reason}"),
        }
    }
}

/// A failure, with enough context to find it: which path, which step, and
/// the sequence of actions that led there.
#[derive(Debug, Clone)]
pub struct Failure {
    pub path: usize,
    pub step: usize,
    pub action: String,
    pub divergence: Divergence,
    /// Every action replayed before this one, in order — the message
    /// sequence that produced the failure.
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

/// Replays one path.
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

    /// Executes one recovered action, then compares the full state.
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

        // Consume first, so that a receive action that also sends (e.g.
        // ReceiveHigherSVC's DiscardAndBroadcast) lands in the right order.
        let fired = match action {
            SpecAction::ReceiveClientRequest { operation, .. } => replica.on_client_request(
                &mut transport,
                NIL_CLIENT_ID,
                // Our port dedups on (client, request_number), which the
                // spec has no counterpart for; a strictly increasing number
                // keeps that guard out of the way so the comparison is of
                // the ported logic, not of an addition.
                replica.log.len() as u64 + 1,
                operation.clone(),
            ),
            SpecAction::ExecuteOp { .. } => replica.step_execute_op().is_some(),
            SpecAction::TimerSendSVC { .. } => replica.on_timer_start_view_change(&mut transport),
            SpecAction::SendDVC { .. } => replica.step_send_dvc(&mut transport),
            SpecAction::SendSV { .. } => replica.step_send_sv(&mut transport),
            SpecAction::ResendSVC { peer, .. } => {
                replica.poll_resend_svc(&mut transport);
                transport.sent.iter().any(|(to, _)| to == peer)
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

        // Fold whatever the action sent into the bag. `SendDVC` at the
        // primary of its own view is the one case where the spec uses
        // `SendAsReceived`, and our port models it as a direct local record
        // with no transport send at all — so the bag entry is added here.
        for (to, msg) in std::mem::take(&mut transport.sent) {
            self.world.send(to, &msg);
        }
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

/// Outcome of replaying one path.
#[derive(Debug, Clone)]
pub enum Outcome {
    Passed { steps: usize },
    Failed(Box<Failure>),
}

/// Replays one path end to end.
pub fn run_path(graph: &Graph, path: &TestPath, replica_count: u32) -> Outcome {
    let mut replay = Replay::new(replica_count);
    let mut prev = &path.start;

    // The path's first state must be Init; if it is not, every later
    // comparison is meaningless, so check it before executing anything.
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
        let action = match crate::view_change::action::recover(&step.action, before, after) {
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
// Abstraction function: implementation state -> TLA+ state
// ----------------------------------------------------------------------

/// Renders the implementation's state in the spec's own vocabulary, so the
/// comparison against TLC is ordinary value equality.
///
/// This is where the ports' deliberate additions get projected away, and
/// it is worth being explicit that the projection is a limit on the oracle:
/// the spec's log entries are `[view_number, operation, client_id]` with
/// `client_id` always `Nil`, while [`vsr_view_change::LogEntry`] also
/// carries a real `client_id` and a `request_number` for de-duplication the
/// spec excludes. Those two fields are unrepresentable in the spec, so a
/// bug confined to them cannot be caught by replay — only by the ports'
/// own tests.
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
    vars.insert("rep_sent_svc".into(), per_replica(&|r| boolean(r.sent_svc)));
    vars.insert("rep_sent_dvc".into(), per_replica(&|r| boolean(r.sent_dvc)));
    vars.insert("rep_sent_sv".into(), per_replica(&|r| boolean(r.sent_sv)));
    // `rep_peer_op_number` is a total function over all replicas in the
    // spec, including r itself; our port omits the self-entry because it is
    // provably never written, so it is rendered back as 0.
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
    // `rep_recv_dvc` is a set of whole DVC *messages*, so each rendered
    // record needs the `dest` our port dropped — which is the holder.
    vars.insert(
        "rep_recv_dvc".into(),
        TlaValue::Tuple(
            (1..=n)
                .map(|id| {
                    let r = &world.replicas[&id];
                    let mut items: Vec<TlaValue> = r
                        .recv_dvc
                        .values()
                        .map(|m| message_to_tla(&Message::DoViewChange(m.clone()), id))
                        .collect();
                    items.sort();
                    TlaValue::Set(items)
                })
                .collect(),
        ),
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
fn dvc_of(r: &Replica<Op>) -> vsr_view_change::message::DoViewChangeMsg<Op> {
    vsr_view_change::message::DoViewChangeMsg {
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

fn log_to_tla(log: &[vsr_view_change::LogEntry<Op>]) -> TlaValue {
    TlaValue::Tuple(log.iter().map(log_entry_to_tla).collect())
}

/// `[view_number |-> ..., operation |-> ..., client_id |-> Nil]` — the
/// three fields `ReceiveClientRequest` actually builds. `request_number` is
/// deliberately not emitted: the spec's action never writes it, so a state
/// containing it could never equal TLC's.
fn log_entry_to_tla(e: &vsr_view_change::LogEntry<Op>) -> TlaValue {
    let mut fields = BTreeMap::new();
    fields.insert("view_number".into(), TlaValue::Int(e.view_number as i64));
    fields.insert("operation".into(), TlaValue::Name(e.operation.clone()));
    fields.insert("client_id".into(), TlaValue::Name("Nil".into()));
    TlaValue::Record(fields)
}

/// Renders one Rust message as the spec's message record, re-attaching the
/// `dest` the port dropped (a `Transport` send already targets one
/// replica, but in the spec `dest` is part of the message's identity as a
/// bag key — two copies of a broadcast to different destinations are
/// different keys).
pub fn message_to_tla(msg: &Message<Op>, dest: ReplicaId) -> TlaValue {
    let mut f = BTreeMap::new();
    let mut put = |k: &str, v: TlaValue| {
        f.insert(k.to_string(), v);
    };
    put("dest", TlaValue::Int(dest as i64));
    put("source", TlaValue::Int(msg.source() as i64));
    put("view_number", TlaValue::Int(msg.view_number() as i64));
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
    }
    TlaValue::Record(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tla::parse_state;

    const INIT: &str = "/\\ rep_sent_dvc = <<FALSE, FALSE, FALSE>>\\n/\\ replicas = 1..3\\n\
        /\\ rep_last_normal_view = <<1, 1, 1>>\\n\
        /\\ rep_peer_op_number = <<<<0, 0, 0>>, <<0, 0, 0>>, <<0, 0, 0>>>>\\n\
        /\\ rep_status = <<Normal, Normal, Normal>>\\n/\\ rep_commit_number = <<0, 0, 0>>\\n\
        /\\ rep_log = <<<<>>, <<>>, <<>>>>\\n/\\ rep_op_number = <<0, 0, 0>>\\n\
        /\\ rep_sent_sv = <<FALSE, FALSE, FALSE>>\\n/\\ rep_view_number = <<1, 1, 1>>\\n\
        /\\ rep_sent_svc = <<FALSE, FALSE, FALSE>>\\n/\\ messages = <<>>\\n\
        /\\ rep_recv_dvc = <<{}, {}, {}>>";

    /// The abstraction function must reproduce TLC's `Init` exactly, or
    /// every later comparison is measured from the wrong origin.
    #[test]
    fn a_fresh_world_matches_the_specs_initial_state() {
        let world = World::new(3);
        let actual = abstract_state(&world);
        let expected = parse_state(INIT).unwrap();
        for var in COMPARED_VARS {
            assert_eq!(actual.get(var), expected.get(var), "{var} differs at Init");
        }
    }

    #[test]
    fn an_empty_bag_renders_as_the_specs_empty_sequence() {
        assert_eq!(
            abstract_state(&World::new(3)).get("messages").unwrap(),
            &TlaValue::Tuple(vec![])
        );
    }

    /// `dest` is part of a message's identity in the bag, so the two copies
    /// of one broadcast must be distinct keys.
    #[test]
    fn broadcast_copies_are_distinct_bag_keys() {
        let mut world = World::new(3);
        let msg = Message::StartViewChange(vsr_view_change::message::StartViewChangeMsg {
            view_number: 2,
            source: 2,
        });
        world.send(1, &msg);
        world.send(3, &msg);
        assert_eq!(world.bag.len(), 2);
        assert!(world.bag.values().all(|&c| c == 1));
    }

    #[test]
    fn discard_decrements_and_keeps_the_key() {
        let mut world = World::new(3);
        let msg = Message::StartViewChange(vsr_view_change::message::StartViewChangeMsg {
            view_number: 2,
            source: 2,
        });
        world.send(1, &msg);
        world.discard(1, &msg).unwrap();
        assert_eq!(world.bag.len(), 1, "the key stays in the domain");
        assert_eq!(*world.bag.values().next().unwrap(), 0);
        // A second delivery of the same copy is not possible.
        assert_eq!(
            world.discard(1, &msg),
            Err(Divergence::MessageNotPending {
                message: message_to_tla(&msg, 1)
            })
        );
    }
}
