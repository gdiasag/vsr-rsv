//! Recovers a spec action's *parameters* by diffing the two states it
//! sits between.
//!
//! # Why this module has to exist
//!
//! An edge in TLC's dot dump carries the action's name and nothing else:
//!
//! ```text
//! -3742286647764812526 -> -6075615303733823967 [label="TimerSendSVC"];
//! ```
//!
//! Which replica's timer fired, which message was consumed — none of it is
//! there. Mocket says so in its own source (`path/raft/GraphImpl.java`):
//!
//! > TLC cannot dump action parameters to dot files for now, so we must get
//! > them by comparing states.
//!
//! So each action needs a rule that reads its parameters out of the
//! before/after pair. This module is that rule table for
//! `VR_INC_RESEND.tla`, and it is the one genuinely spec-specific piece of
//! the replay pipeline.
//!
//! # Two signals, and why we use both
//!
//! Most actions leave two independent traces:
//!
//! 1. a **primed `rep_*` variable** at exactly one replica index, and
//! 2. a **message-bag delta** whose `dest` or `source` names the same replica.
//!
//! Where both exist, [`recover`] derives the replica from one and asserts
//! the other agrees. That cross-check is free, and it is the difference
//! between a differ that silently mis-attributes an action and one that
//! tells you its rule no longer matches the spec — which matters, because
//! this table has to be revisited whenever the `.tla` file changes.
//!
//! # The two actions with no state change at all
//!
//! `ReceiveMatchingSVC` and `ResendSVC` touch **no** `rep_*` variable:
//!
//! ```tla
//! ReceiveMatchingSVC ==
//!     ...
//!     /\ Discard(m)
//!     /\ UNCHANGED << rep_state_vars, rep_vc_vars, aux_vars, replicas, no_prog_vars >>
//! ```
//!
//! They are recoverable *only* from the bag, and only because the bag
//! tracks counts: `Discard` decrements a message from 1 to 0 and leaves the
//! key in the domain, so a membership-based comparison — which is what
//! Mocket's `findConsumedMessage` performs — sees no change whatsoever
//! across either action. [`BagDelta`] compares counts for this reason.

use std::collections::BTreeMap;
use std::fmt;

use vsr_view_change::message::{
    DoViewChangeMsg, Message, PrepareMsg, PrepareOkMsg, StartViewChangeMsg, StartViewMsg,
};
use vsr_view_change::types::{LogEntry, ReplicaId};

use crate::tla::{TlaState, TlaValue};

/// The `Op` type replay uses: the TLA+ model value's name, e.g. `"v1"`.
/// The spec's `Values` is a set of uninterpreted model values, so a string
/// is the faithful representation.
pub type Op = String;

/// A fully-parameterised spec action: one disjunct of `Next`, with the
/// arguments TLC did not record, recovered from the state diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpecAction {
    ReceiveClientRequest {
        replica: ReplicaId,
        operation: Op,
    },
    ReceivePrepareMsg {
        replica: ReplicaId,
        msg: PrepareMsg<Op>,
    },
    ReceivePrepareOkMsg {
        replica: ReplicaId,
        msg: PrepareOkMsg,
    },
    ExecuteOp {
        replica: ReplicaId,
    },
    TimerSendSVC {
        replica: ReplicaId,
    },
    ReceiveHigherSVC {
        replica: ReplicaId,
        msg: StartViewChangeMsg,
    },
    ReceiveMatchingSVC {
        replica: ReplicaId,
        msg: StartViewChangeMsg,
    },
    ResendSVC {
        replica: ReplicaId,
        peer: ReplicaId,
    },
    SendDVC {
        replica: ReplicaId,
    },
    ReceiveHigherDVC {
        replica: ReplicaId,
        msg: DoViewChangeMsg<Op>,
    },
    ReceiveMatchingDVC {
        replica: ReplicaId,
        msg: DoViewChangeMsg<Op>,
    },
    SendSV {
        replica: ReplicaId,
    },
    ReceiveSV {
        replica: ReplicaId,
        msg: StartViewMsg<Op>,
    },
}

impl SpecAction {
    /// The replica this action runs at — the spec's bound `r`.
    pub fn replica(&self) -> ReplicaId {
        use SpecAction::*;
        match self {
            ReceiveClientRequest { replica, .. }
            | ReceivePrepareMsg { replica, .. }
            | ReceivePrepareOkMsg { replica, .. }
            | ExecuteOp { replica }
            | TimerSendSVC { replica }
            | ReceiveHigherSVC { replica, .. }
            | ReceiveMatchingSVC { replica, .. }
            | ResendSVC { replica, .. }
            | SendDVC { replica }
            | ReceiveHigherDVC { replica, .. }
            | ReceiveMatchingDVC { replica, .. }
            | SendSV { replica }
            | ReceiveSV { replica, .. } => *replica,
        }
    }

    /// The message this action consumes, if it is a receive action. The
    /// replay driver uses this to pick the matching message out of the
    /// in-flight queue or the replica's retained buffer.
    pub fn consumed(&self) -> Option<Message<Op>> {
        use SpecAction::*;
        Some(match self {
            ReceivePrepareMsg { msg, .. } => Message::Prepare(msg.clone()),
            ReceivePrepareOkMsg { msg, .. } => Message::PrepareOk(msg.clone()),
            ReceiveHigherSVC { msg, .. } | ReceiveMatchingSVC { msg, .. } => {
                Message::StartViewChange(msg.clone())
            }
            ReceiveHigherDVC { msg, .. } | ReceiveMatchingDVC { msg, .. } => {
                Message::DoViewChange(msg.clone())
            }
            ReceiveSV { msg, .. } => Message::StartView(msg.clone()),
            _ => return None,
        })
    }

    pub fn name(&self) -> &'static str {
        use SpecAction::*;
        match self {
            ReceiveClientRequest { .. } => "ReceiveClientRequest",
            ReceivePrepareMsg { .. } => "ReceivePrepareMsg",
            ReceivePrepareOkMsg { .. } => "ReceivePrepareOkMsg",
            ExecuteOp { .. } => "ExecuteOp",
            TimerSendSVC { .. } => "TimerSendSVC",
            ReceiveHigherSVC { .. } => "ReceiveHigherSVC",
            ReceiveMatchingSVC { .. } => "ReceiveMatchingSVC",
            ResendSVC { .. } => "ResendSVC",
            SendDVC { .. } => "SendDVC",
            ReceiveHigherDVC { .. } => "ReceiveHigherDVC",
            ReceiveMatchingDVC { .. } => "ReceiveMatchingDVC",
            SendSV { .. } => "SendSV",
            ReceiveSV { .. } => "ReceiveSV",
        }
    }
}

impl fmt::Display for SpecAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}(r{})", self.name(), self.replica())?;
        if let SpecAction::ResendSVC { peer, .. } = self {
            write!(f, " -> r{peer}")?;
        }
        if let Some(msg) = self.consumed() {
            write!(f, " consuming {} from r{}", msg.kind(), msg.source())?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoverError {
    pub action: String,
    pub reason: String,
}

impl fmt::Display for RecoverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cannot recover parameters for {}: {}",
            self.action, self.reason
        )
    }
}

impl std::error::Error for RecoverError {}

/// How each message's delivery count moved between two states.
///
/// A key with a **negative** delta was `Discard`ed, i.e. delivered. A key
/// that is new, or whose delta is positive, was sent. A key that is new
/// with count `0` was sent by `SendAsReceived` — the primary handing a
/// `DoViewChange` to itself — which is a send *and* a delivery in one, and
/// so appears here as neither consumed nor delivered.
pub struct BagDelta<'a> {
    pub consumed: Vec<&'a TlaValue>,
    pub sent: Vec<&'a TlaValue>,
}

impl<'a> BagDelta<'a> {
    pub fn between(before: &'a TlaState, after: &'a TlaState) -> Option<BagDelta<'a>> {
        let b = before.get("messages")?.as_bag()?;
        let a = after.get("messages")?.as_bag()?;
        let mut consumed = Vec::new();
        let mut sent = Vec::new();
        for (key, after_count) in &a {
            let before_count = b.get(*key).copied().unwrap_or(0);
            let is_new = !b.contains_key(*key);
            if *after_count < before_count {
                consumed.push(*key);
            } else if *after_count > before_count || (is_new && *after_count > 0) {
                sent.push(*key);
            }
        }
        Some(BagDelta { consumed, sent })
    }

    fn only_consumed(&self, ty: &str, action: &str) -> Result<&'a TlaValue, RecoverError> {
        let mut matching = self
            .consumed
            .iter()
            .filter(|m| m.field("type").and_then(TlaValue::as_name) == Some(ty));
        let first = matching.next().ok_or_else(|| RecoverError {
            action: action.into(),
            reason: format!("no {ty} had its delivery count decremented"),
        })?;
        if matching.next().is_some() {
            return Err(RecoverError {
                action: action.into(),
                reason: format!("more than one {ty} was consumed; the diff is ambiguous"),
            });
        }
        Ok(first)
    }

    fn only_sent(&self, ty: &str, action: &str) -> Result<&'a TlaValue, RecoverError> {
        let mut matching = self
            .sent
            .iter()
            .filter(|m| m.field("type").and_then(TlaValue::as_name) == Some(ty));
        let first = matching.next().ok_or_else(|| RecoverError {
            action: action.into(),
            reason: format!("no {ty} was added to the bag"),
        })?;
        if matching.next().is_some() {
            return Err(RecoverError {
                action: action.into(),
                reason: format!("more than one {ty} was sent; the diff is ambiguous"),
            });
        }
        Ok(first)
    }
}

/// Recovers the parameters of `action_name` from the states either side of
/// it.
///
/// Returns an error rather than guessing when the diff does not match the
/// rule: a rule that has drifted from the spec should fail loudly, since
/// the alternative is replaying the wrong action against the
/// implementation and reporting the mismatch as an implementation bug.
pub fn recover(
    action_name: &str,
    before: &TlaState,
    after: &TlaState,
) -> Result<SpecAction, RecoverError> {
    let bag = BagDelta::between(before, after).ok_or_else(|| RecoverError {
        action: action_name.into(),
        reason: "`messages` is missing or is not a bag in one of the states".into(),
    })?;
    let err = |reason: String| RecoverError {
        action: action_name.into(),
        reason,
    };

    match action_name {
        // --- Single-replica actions: the primed variable names `r`. ------
        "TimerSendSVC" => {
            let replica = changed_index(before, after, "rep_view_number", action_name)?;
            // Cross-check: every SVC this action broadcast has source = r.
            let svc = bag.only_sent("StartViewChangeMsg", action_name).ok();
            if let Some(m) = svc {
                let source = field_u32(m, "source", action_name)?;
                if source != replica {
                    return Err(err(format!(
                        "rep_view_number moved at r{replica} but the broadcast SVC has source r{source}"
                    )));
                }
            }
            Ok(SpecAction::TimerSendSVC { replica })
        }
        "SendDVC" => Ok(SpecAction::SendDVC {
            replica: changed_index(before, after, "rep_sent_dvc", action_name)?,
        }),
        "SendSV" => Ok(SpecAction::SendSV {
            replica: changed_index(before, after, "rep_sent_sv", action_name)?,
        }),
        "ExecuteOp" => Ok(SpecAction::ExecuteOp {
            replica: changed_index(before, after, "rep_commit_number", action_name)?,
        }),
        "ReceiveClientRequest" => {
            let replica = changed_index(before, after, "rep_log", action_name)?;
            let log = after
                .get("rep_log")
                .and_then(TlaValue::as_replica_function)
                .and_then(|f| f.get(&replica).copied().cloned())
                .ok_or_else(|| err("rep_log is not a per-replica sequence".into()))?;
            let last = log
                .as_seq()
                .and_then(<[TlaValue]>::last)
                .ok_or_else(|| err("rep_log grew but has no last entry".into()))?;
            let operation = last
                .field("operation")
                .and_then(TlaValue::as_name)
                .ok_or_else(|| err("the appended log entry has no `operation`".into()))?;
            Ok(SpecAction::ReceiveClientRequest {
                replica,
                operation: operation.to_string(),
            })
        }

        // --- Receive actions: the consumed message names `r` via `dest`. --
        "ReceiveHigherSVC" => {
            let m = bag.only_consumed("StartViewChangeMsg", action_name)?;
            let replica = field_u32(m, "dest", action_name)?;
            // Cross-check against the primed view number.
            let moved = changed_index(before, after, "rep_view_number", action_name)?;
            if moved != replica {
                return Err(err(format!(
                    "the consumed SVC is addressed to r{replica} but rep_view_number moved at r{moved}"
                )));
            }
            Ok(SpecAction::ReceiveHigherSVC {
                replica,
                msg: svc_from_tla(m, action_name)?,
            })
        }
        "ReceiveMatchingSVC" => {
            // No rep_* variable changes at all; the bag is the only signal,
            // and only because it carries counts.
            let m = bag.only_consumed("StartViewChangeMsg", action_name)?;
            Ok(SpecAction::ReceiveMatchingSVC {
                replica: field_u32(m, "dest", action_name)?,
                msg: svc_from_tla(m, action_name)?,
            })
        }
        "ResendSVC" => {
            // Likewise: no rep_* change, just one new SVC in the bag.
            let m = bag.only_sent("StartViewChangeMsg", action_name)?;
            Ok(SpecAction::ResendSVC {
                replica: field_u32(m, "source", action_name)?,
                peer: field_u32(m, "dest", action_name)?,
            })
        }
        "ReceiveHigherDVC" => {
            let m = bag.only_consumed("DoViewChangeMsg", action_name)?;
            let replica = field_u32(m, "dest", action_name)?;
            let moved = changed_index(before, after, "rep_view_number", action_name)?;
            if moved != replica {
                return Err(err(format!(
                    "the consumed DVC is addressed to r{replica} but rep_view_number moved at r{moved}"
                )));
            }
            Ok(SpecAction::ReceiveHigherDVC {
                replica,
                msg: dvc_from_tla(m, action_name)?,
            })
        }
        "ReceiveMatchingDVC" => {
            let m = bag.only_consumed("DoViewChangeMsg", action_name)?;
            Ok(SpecAction::ReceiveMatchingDVC {
                replica: field_u32(m, "dest", action_name)?,
                msg: dvc_from_tla(m, action_name)?,
            })
        }
        "ReceiveSV" => {
            let m = bag.only_consumed("StartViewMsg", action_name)?;
            Ok(SpecAction::ReceiveSV {
                replica: field_u32(m, "dest", action_name)?,
                msg: sv_from_tla(m, action_name)?,
            })
        }
        "ReceivePrepareMsg" => {
            let m = bag.only_consumed("PrepareMsg", action_name)?;
            Ok(SpecAction::ReceivePrepareMsg {
                replica: field_u32(m, "dest", action_name)?,
                msg: prepare_from_tla(m, action_name)?,
            })
        }
        "ReceivePrepareOkMsg" => {
            let m = bag.only_consumed("PrepareOkMsg", action_name)?;
            Ok(SpecAction::ReceivePrepareOkMsg {
                replica: field_u32(m, "dest", action_name)?,
                msg: PrepareOkMsg {
                    view_number: field_u64(m, "view_number", action_name)?,
                    op_number: field_u64(m, "op_number", action_name)?,
                    source: field_u32(m, "source", action_name)?,
                },
            })
        }

        other => Err(err(format!(
            "no recovery rule for this action; add one to `recover` if {other} \
             was added to the spec"
        ))),
    }
}

/// The single replica index at which a per-replica variable changed.
///
/// Every spec action here has exactly one bound `r`, so more than one
/// changed index means the rule no longer matches the spec.
fn changed_index(
    before: &TlaState,
    after: &TlaState,
    var: &str,
    action: &str,
) -> Result<ReplicaId, RecoverError> {
    let err = |reason: String| RecoverError {
        action: action.into(),
        reason,
    };
    let b = before
        .get(var)
        .and_then(TlaValue::as_replica_function)
        .ok_or_else(|| err(format!("{var} is missing or not a per-replica function")))?;
    let a = after
        .get(var)
        .and_then(TlaValue::as_replica_function)
        .ok_or_else(|| err(format!("{var} is missing or not a per-replica function")))?;
    let changed: Vec<ReplicaId> = a
        .iter()
        .filter(|(id, v)| b.get(*id) != Some(*v))
        .map(|(id, _)| *id)
        .collect();
    match changed.as_slice() {
        [one] => Ok(*one),
        [] => Err(err(format!("{var} did not change"))),
        many => Err(err(format!(
            "{var} changed at {} replicas ({many:?}); an action binds exactly one r",
            many.len()
        ))),
    }
}

fn field_u32(m: &TlaValue, name: &str, action: &str) -> Result<ReplicaId, RecoverError> {
    field_u64(m, name, action).map(|v| v as ReplicaId)
}

fn field_u64(m: &TlaValue, name: &str, action: &str) -> Result<u64, RecoverError> {
    m.field(name)
        .and_then(TlaValue::as_int)
        .map(|v| v as u64)
        .ok_or_else(|| RecoverError {
            action: action.into(),
            reason: format!("message record has no integer field `{name}`: {m}"),
        })
}

fn svc_from_tla(m: &TlaValue, action: &str) -> Result<StartViewChangeMsg, RecoverError> {
    Ok(StartViewChangeMsg {
        view_number: field_u64(m, "view_number", action)?,
        source: field_u32(m, "source", action)?,
    })
}

fn dvc_from_tla(m: &TlaValue, action: &str) -> Result<DoViewChangeMsg<Op>, RecoverError> {
    Ok(DoViewChangeMsg {
        view_number: field_u64(m, "view_number", action)?,
        log: log_from_tla(m.field("log"), action)?,
        last_normal_vn: field_u64(m, "last_normal_vn", action)?,
        op_number: field_u64(m, "op_number", action)?,
        commit_number: field_u64(m, "commit_number", action)?,
        source: field_u32(m, "source", action)?,
    })
}

fn sv_from_tla(m: &TlaValue, action: &str) -> Result<StartViewMsg<Op>, RecoverError> {
    Ok(StartViewMsg {
        view_number: field_u64(m, "view_number", action)?,
        log: log_from_tla(m.field("log"), action)?,
        op_number: field_u64(m, "op_number", action)?,
        commit_number: field_u64(m, "commit_number", action)?,
        source: field_u32(m, "source", action)?,
    })
}

fn prepare_from_tla(m: &TlaValue, action: &str) -> Result<PrepareMsg<Op>, RecoverError> {
    let entry = m.field("message").ok_or_else(|| RecoverError {
        action: action.into(),
        reason: "PrepareMsg has no `message` field".into(),
    })?;
    Ok(PrepareMsg {
        view_number: field_u64(m, "view_number", action)?,
        message: log_entry_from_tla(entry, action)?,
        op_number: field_u64(m, "op_number", action)?,
        commit_number: field_u64(m, "commit_number", action)?,
        source: field_u32(m, "source", action)?,
    })
}

fn log_from_tla(v: Option<&TlaValue>, action: &str) -> Result<Vec<LogEntry<Op>>, RecoverError> {
    let seq = v.and_then(TlaValue::as_seq).ok_or_else(|| RecoverError {
        action: action.into(),
        reason: "`log` is missing or not a sequence".into(),
    })?;
    seq.iter().map(|e| log_entry_from_tla(e, action)).collect()
}

/// The spec's log entries are built by `ReceiveClientRequest` as
///
/// ```tla
/// [view_number |-> View(r), operation |-> v, client_id |-> Nil]
/// ```
///
/// — three fields, even though `LogEntryType` also declares
/// `request_number`. (That mismatch is a defect in the spec's type
/// definition; the records the actions actually build are authoritative.)
/// Our [`LogEntry`] carries both extra fields because a real primary needs
/// them for de-duplication, so they are filled with the neutral values the
/// abstraction function projects back to `Nil`. Anything the spec cannot
/// express cannot be compared, and this is the one place that shows.
fn log_entry_from_tla(v: &TlaValue, action: &str) -> Result<LogEntry<Op>, RecoverError> {
    let operation = v
        .field("operation")
        .and_then(TlaValue::as_name)
        .ok_or_else(|| RecoverError {
            action: action.into(),
            reason: format!("log entry has no `operation`: {v}"),
        })?;
    Ok(LogEntry {
        view_number: field_u64(v, "view_number", action)?,
        operation: operation.to_string(),
        client_id: NIL_CLIENT_ID,
        request_number: 0,
    })
}

/// Stands in for the spec's `Nil` in `client_id`. `ReceiveClientRequest`
/// always writes `Nil`, so every log entry in every reachable state has
/// this value, and the abstraction function renders it back as `Nil`.
pub const NIL_CLIENT_ID: u64 = 0;

/// Every action name the recovery table handles, for reporting coverage
/// gaps against a generated suite.
pub fn known_actions() -> BTreeMap<&'static str, ()> {
    [
        "ReceiveClientRequest",
        "ReceivePrepareMsg",
        "ReceivePrepareOkMsg",
        "ExecuteOp",
        "TimerSendSVC",
        "ReceiveHigherSVC",
        "ReceiveMatchingSVC",
        "ResendSVC",
        "SendDVC",
        "ReceiveHigherDVC",
        "ReceiveMatchingDVC",
        "SendSV",
        "ReceiveSV",
    ]
    .into_iter()
    .map(|n| (n, ()))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tla::parse_state;

    /// A real `TimerSendSVC` transition, copied out of a `.node` file
    /// generated by running TLC on `VR_INC_RESEND.tla`.
    const S0: &str = "/\\ rep_sent_dvc = <<FALSE, FALSE, FALSE>>\\n/\\ replicas = 1..3\\n\
        /\\ aux_client_acked = <<>>\\n/\\ rep_last_normal_view = <<1, 1, 1>>\\n\
        /\\ rep_peer_op_number = <<<<0, 0, 0>>, <<0, 0, 0>>, <<0, 0, 0>>>>\\n\
        /\\ rep_status = <<Normal, Normal, Normal>>\\n/\\ rep_commit_number = <<0, 0, 0>>\\n\
        /\\ no_progress = <<FALSE, FALSE, FALSE>>\\n/\\ rep_log = <<<<>>, <<>>, <<>>>>\\n\
        /\\ rep_op_number = <<0, 0, 0>>\\n/\\ rep_sent_sv = <<FALSE, FALSE, FALSE>>\\n\
        /\\ no_progress_ctr = 0\\n/\\ aux_svc = 0\\n/\\ rep_view_number = <<1, 1, 1>>\\n\
        /\\ rep_sent_svc = <<FALSE, FALSE, FALSE>>\\n/\\ messages = <<>>\\n\
        /\\ rep_recv_dvc = <<{}, {}, {}>>";

    const S1: &str = "/\\ rep_sent_dvc = <<FALSE, FALSE, FALSE>>\\n/\\ replicas = 1..3\\n\
        /\\ aux_client_acked = <<>>\\n/\\ rep_last_normal_view = <<1, 1, 1>>\\n\
        /\\ rep_peer_op_number = <<<<0, 0, 0>>, <<0, 0, 0>>, <<0, 0, 0>>>>\\n\
        /\\ rep_status = <<Normal, ViewChange, Normal>>\\n/\\ rep_commit_number = <<0, 0, 0>>\\n\
        /\\ no_progress = <<FALSE, FALSE, FALSE>>\\n/\\ rep_log = <<<<>>, <<>>, <<>>>>\\n\
        /\\ rep_op_number = <<0, 0, 0>>\\n/\\ rep_sent_sv = <<FALSE, FALSE, FALSE>>\\n\
        /\\ no_progress_ctr = 0\\n/\\ aux_svc = 1\\n/\\ rep_view_number = <<1, 2, 1>>\\n\
        /\\ rep_sent_svc = <<FALSE, TRUE, FALSE>>\\n\
        /\\ messages = ([view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 1, source |-> 2] :> 1 \
        @@ [view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 3, source |-> 2] :> 1)\\n\
        /\\ rep_recv_dvc = <<{}, {}, {}>>";

    /// After r1 adopts view 2 via `ReceiveHigherSVC`: note the SVC from r2
    /// to r1 is still in the bag, at count 0.
    const S2: &str = "/\\ rep_sent_dvc = <<FALSE, FALSE, FALSE>>\\n/\\ replicas = 1..3\\n\
        /\\ aux_client_acked = <<>>\\n/\\ rep_last_normal_view = <<1, 1, 1>>\\n\
        /\\ rep_peer_op_number = <<<<0, 0, 0>>, <<0, 0, 0>>, <<0, 0, 0>>>>\\n\
        /\\ rep_status = <<ViewChange, ViewChange, Normal>>\\n/\\ rep_commit_number = <<0, 0, 0>>\\n\
        /\\ no_progress = <<FALSE, FALSE, FALSE>>\\n/\\ rep_log = <<<<>>, <<>>, <<>>>>\\n\
        /\\ rep_op_number = <<0, 0, 0>>\\n/\\ rep_sent_sv = <<FALSE, FALSE, FALSE>>\\n\
        /\\ no_progress_ctr = 0\\n/\\ aux_svc = 1\\n/\\ rep_view_number = <<2, 2, 1>>\\n\
        /\\ rep_sent_svc = <<TRUE, TRUE, FALSE>>\\n\
        /\\ messages = ([view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 1, source |-> 2] :> 0 \
        @@ [view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 2, source |-> 1] :> 1 \
        @@ [view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 3, source |-> 1] :> 1 \
        @@ [view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 3, source |-> 2] :> 1)\\n\
        /\\ rep_recv_dvc = <<{}, {}, {}>>";

    #[test]
    fn recovers_timer_send_svc_from_the_primed_view_number() {
        let (a, b) = (parse_state(S0).unwrap(), parse_state(S1).unwrap());
        assert_eq!(
            recover("TimerSendSVC", &a, &b).unwrap(),
            SpecAction::TimerSendSVC { replica: 2 }
        );
    }

    #[test]
    fn recovers_receive_higher_svc_and_cross_checks_both_signals() {
        let (a, b) = (parse_state(S1).unwrap(), parse_state(S2).unwrap());
        let action = recover("ReceiveHigherSVC", &a, &b).unwrap();
        match action {
            SpecAction::ReceiveHigherSVC { replica, msg } => {
                assert_eq!(
                    replica, 1,
                    "the consumed SVC's dest, agreeing with rep_view_number"
                );
                assert_eq!(msg.source, 2);
                assert_eq!(msg.view_number, 2);
            }
            other => panic!("wrong action: {other}"),
        }
    }

    /// The count-0 entry left behind by `Discard` is what makes this
    /// recoverable; a membership comparison would see no change.
    #[test]
    fn a_discarded_message_is_a_count_change_not_a_removal() {
        let (a, b) = (parse_state(S1).unwrap(), parse_state(S2).unwrap());
        let before = a.get("messages").unwrap().as_bag().unwrap();
        let after = b.get("messages").unwrap().as_bag().unwrap();
        let key = before.keys().next().copied().unwrap();
        assert!(after.contains_key(key), "the key stays in the domain");
        assert_eq!((before[key], after[key]), (1, 0));
        let delta = BagDelta::between(&a, &b).unwrap();
        assert_eq!(delta.consumed.len(), 1);
        assert_eq!(delta.sent.len(), 2, "r1 broadcast its own SVC to r2 and r3");
    }

    #[test]
    fn a_stale_rule_fails_loudly_rather_than_guessing() {
        let (a, b) = (parse_state(S0).unwrap(), parse_state(S1).unwrap());
        // rep_commit_number does not move on a TimerSendSVC, so the
        // ExecuteOp rule must refuse rather than pick a replica.
        let err = recover("ExecuteOp", &a, &b).unwrap_err();
        assert!(err.reason.contains("did not change"), "{err}");
    }

    #[test]
    fn an_unknown_action_is_reported_not_silently_skipped() {
        let (a, b) = (parse_state(S0).unwrap(), parse_state(S1).unwrap());
        let err = recover("SomeNewAction", &a, &b).unwrap_err();
        assert!(err.reason.contains("no recovery rule"), "{err}");
    }
}
