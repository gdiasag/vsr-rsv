//! Recovers a `VR_STATE_TRANSFER.tla` action's parameters by diffing the
//! two states it sits between.
//!
//! Read [`crate::view_change::action`] first for why this is necessary at
//! all — TLC's dot dump records an action's name and nothing else. This
//! module is the same idea for the other spec, and it is **not** a copy:
//! the two specs disagree on which variables exist and on what each action
//! touches, so most rules differ.
//!
//! # Three actions change nothing but the bag
//!
//! Against one in `VR_INC_RESEND.tla`. `VR_STATE_TRANSFER.tla` drops the
//! `rep_recv_dvc` variable, and with it `UpdateDVCsTracker`, so:
//!
//! ```tla
//! ReceiveMatchingDVC ==
//!     ...
//!     /\ Discard(m)
//!     /\ UNCHANGED << rep_state_vars, rep_vc_vars, aux_vars, replicas, no_prog_vars >>
//! ```
//!
//! leaves no trace outside `messages` — where its counterpart in the other
//! spec at least moved `rep_recv_dvc`. `ReceiveMatchingSVC` and
//! `ReceiveGetState` are the same. All three are recoverable only because
//! the bag is compared by *count*: `Discard` decrements a message from 1 to
//! 0 and leaves the key in the domain, so a membership comparison would see
//! these three actions do nothing whatsoever.
//!
//! # `ReceiveGetState` needs a rule shape the other spec never requires
//!
//! Every other receive action names its replica through the consumed
//! message's `dest`. `GetState` is the exception:
//!
//! ```tla
//! SendGetState ==
//!     ...
//!     /\ SendOnce([type |-> GetStateMsg, ..., dest |-> AnyDest, source |-> r])
//! ```
//!
//! `AnyDest` is a modelling device — one bag entry that whichever replica
//! the checker picks may claim — so the consumed message names nobody. `r`
//! comes instead from the `NewState` the action *sends*, whose `source` is
//! the responder. [`crate::state_transfer::driver`] explains how the same
//! device is reconciled on the implementation side.

use std::collections::BTreeMap;
use std::fmt;

use vsr_state_transfer::message::{
    DoViewChangeMsg, GetStateMsg, Message, NewStateMsg, PrepareMsg, PrepareOkMsg,
    StartViewChangeMsg, StartViewMsg,
};
use vsr_state_transfer::types::{LogEntry, OpNumber, ReplicaId};

use crate::tla::{TlaState, TlaValue};

/// The `Op` type replay uses: the TLA+ model value's name, e.g. `"v1"`.
pub type Op = String;

/// A fully-parameterised spec action.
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
    /// Fires *on* a `Prepare` without consuming it — the only action in
    /// either spec that leaves its trigger in the bag. `msg` is that
    /// trigger.
    SendGetState {
        replica: ReplicaId,
        trigger: PrepareMsg<Op>,
    },
    ReceiveGetState {
        replica: ReplicaId,
        msg: GetStateMsg,
    },
    ReceiveNewState {
        replica: ReplicaId,
        msg: NewStateMsg<Op>,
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
    pub fn replica(&self) -> ReplicaId {
        use SpecAction::*;
        match self {
            ReceiveClientRequest { replica, .. }
            | ReceivePrepareMsg { replica, .. }
            | ReceivePrepareOkMsg { replica, .. }
            | ExecuteOp { replica }
            | SendGetState { replica, .. }
            | ReceiveGetState { replica, .. }
            | ReceiveNewState { replica, .. }
            | TimerSendSVC { replica }
            | ReceiveHigherSVC { replica, .. }
            | ReceiveMatchingSVC { replica, .. }
            | SendDVC { replica }
            | ReceiveHigherDVC { replica, .. }
            | ReceiveMatchingDVC { replica, .. }
            | SendSV { replica }
            | ReceiveSV { replica, .. } => *replica,
        }
    }

    /// The message this action consumes, if it is a receive action.
    ///
    /// `SendGetState` returns `None` despite being triggered by a
    /// `Prepare`: the spec's `UNCHANGED` list omits `messages`, so the
    /// trigger stays in the bag at its current count and is delivered
    /// again later, once `ReceiveNewState` has closed the gap.
    pub fn consumed(&self) -> Option<Message<Op>> {
        use SpecAction::*;
        Some(match self {
            ReceivePrepareMsg { msg, .. } => Message::Prepare(msg.clone()),
            ReceivePrepareOkMsg { msg, .. } => Message::PrepareOk(msg.clone()),
            ReceiveGetState { msg, .. } => Message::GetState(msg.clone()),
            ReceiveNewState { msg, .. } => Message::NewState(msg.clone()),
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
            SendGetState { .. } => "SendGetState",
            ReceiveGetState { .. } => "ReceiveGetState",
            ReceiveNewState { .. } => "ReceiveNewState",
            TimerSendSVC { .. } => "TimerSendSVC",
            ReceiveHigherSVC { .. } => "ReceiveHigherSVC",
            ReceiveMatchingSVC { .. } => "ReceiveMatchingSVC",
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
        if let Some(msg) = self.consumed() {
            write!(f, " consuming {} from r{}", msg.kind(), msg.source())?;
        }
        if let SpecAction::SendGetState { trigger, .. } = self {
            write!(f, " on Prepare op={} (retained)", trigger.op_number)?;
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

/// How each message's delivery count moved between two states. Identical
/// in shape to the view-change crate's version; kept separate because the
/// two message vocabularies are different and nothing is shared between
/// the two targets.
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

    fn only(
        &self,
        which: &[&'a TlaValue],
        ty: &str,
        action: &str,
        verb: &str,
    ) -> Result<&'a TlaValue, RecoverError> {
        let mut matching = which
            .iter()
            .filter(|m| m.field("type").and_then(TlaValue::as_name) == Some(ty));
        let first = matching.next().ok_or_else(|| RecoverError {
            action: action.into(),
            reason: format!("no {ty} was {verb}"),
        })?;
        if matching.next().is_some() {
            return Err(RecoverError {
                action: action.into(),
                reason: format!("more than one {ty} was {verb}; the diff is ambiguous"),
            });
        }
        Ok(first)
    }

    fn only_consumed(&self, ty: &str, action: &str) -> Result<&'a TlaValue, RecoverError> {
        self.only(&self.consumed, ty, action, "delivered")
    }

    fn only_sent(&self, ty: &str, action: &str) -> Result<&'a TlaValue, RecoverError> {
        self.only(&self.sent, ty, action, "added to the bag")
    }
}

/// Recovers the parameters of `action_name` from the states either side of
/// it. Fails loudly rather than guessing when the diff does not match the
/// rule.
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
        // --- Single-replica actions ------------------------------------
        "TimerSendSVC" => {
            let replica = changed_index(before, after, "rep_view_number", action_name)?;
            if let Ok(m) = bag.only_sent("StartViewChangeMsg", action_name) {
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
        // Note: unlike VR_INC_RESEND.tla, `SendSV` here leaves
        // `rep_view_number` UNCHANGED, so `rep_sent_sv` is the signal.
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
            Ok(SpecAction::ReceiveClientRequest {
                replica,
                operation: operation_of(last, action_name)?,
            })
        }

        // --- State transfer --------------------------------------------
        "SendGetState" => {
            // Two signals: the status flips to StateTransfer, and a
            // GetState appears whose `source` must be the same replica.
            let replica = changed_index(before, after, "rep_status", action_name)?;
            let sent = bag.only_sent("GetStateMsg", action_name)?;
            let source = field_u32(sent, "source", action_name)?;
            if source != replica {
                return Err(err(format!(
                    "rep_status moved at r{replica} but the GetState has source r{source}"
                )));
            }
            // The trigger is the Prepare the action reacted to but did not
            // discard. It has to satisfy `SendGetState`'s whole guard, not
            // just the view — in particular `m.op_number > rep_op_number[r]
            // + 1`, the gap of more than one operation. Without that
            // conjunct this could pick a Prepare that is merely the next
            // one, which the implementation would route to
            // `ReceivePrepareMsg` instead and the driver would then report
            // as a spurious "action not enabled".
            //
            // Several Prepares may qualify at once; any of them is a
            // faithful trigger, because the action's effect does not depend
            // on which (the `GetState` carries the view and the requester's
            // own commit number, never anything from the trigger).
            let view = field_u64(sent, "view_number", action_name)?;
            let own_op = before
                .get("rep_op_number")
                .and_then(TlaValue::as_replica_function)
                .and_then(|f| f.get(&replica).and_then(|v| v.as_int()))
                .ok_or_else(|| err("rep_op_number is not a per-replica function".into()))?;
            let trigger = before
                .get("messages")
                .and_then(TlaValue::as_bag)
                .and_then(|bag| {
                    bag.into_iter()
                        .filter(|(m, count)| {
                            let f = |n: &str| m.field(n).and_then(TlaValue::as_int);
                            *count > 0
                                && m.field("type").and_then(TlaValue::as_name) == Some("PrepareMsg")
                                && f("dest") == Some(replica as i64)
                                && f("view_number") == Some(view as i64)
                                && f("op_number").is_some_and(|op| op > own_op + 1)
                        })
                        .map(|(m, _)| m)
                        .next()
                })
                .ok_or_else(|| {
                    err(format!(
                        "no undelivered Prepare for view {view}, addressed to r{replica}, \
                         with an op number past {} could have triggered this",
                        own_op + 1
                    ))
                })?;
            Ok(SpecAction::SendGetState {
                replica,
                trigger: prepare_from_tla(trigger, action_name)?,
            })
        }
        "ReceiveGetState" => {
            // The consumed GetState is addressed to AnyDest and so names
            // nobody; the responder is the NewState's source.
            let consumed = bag.only_consumed("GetStateMsg", action_name)?;
            let reply = bag.only_sent("NewStateMsg", action_name)?;
            Ok(SpecAction::ReceiveGetState {
                replica: field_u32(reply, "source", action_name)?,
                msg: GetStateMsg {
                    view_number: field_u64(consumed, "view_number", action_name)?,
                    op_number: field_u64(consumed, "op_number", action_name)?,
                    source: field_u32(consumed, "source", action_name)?,
                },
            })
        }
        "ReceiveNewState" => {
            let m = bag.only_consumed("NewStateMsg", action_name)?;
            let replica = field_u32(m, "dest", action_name)?;
            let moved = changed_index(before, after, "rep_status", action_name)?;
            if moved != replica {
                return Err(err(format!(
                    "the consumed NewState is addressed to r{replica} but rep_status moved at r{moved}"
                )));
            }
            Ok(SpecAction::ReceiveNewState {
                replica,
                msg: new_state_from_tla(m, action_name)?,
            })
        }

        // --- Receive actions -------------------------------------------
        "ReceiveHigherSVC" => {
            let m = bag.only_consumed("StartViewChangeMsg", action_name)?;
            let replica = field_u32(m, "dest", action_name)?;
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
            let m = bag.only_consumed("StartViewChangeMsg", action_name)?;
            Ok(SpecAction::ReceiveMatchingSVC {
                replica: field_u32(m, "dest", action_name)?,
                msg: svc_from_tla(m, action_name)?,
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
        // Bag-only in this spec: `rep_recv_dvc` does not exist here, so
        // unlike VR_INC_RESEND.tla this action leaves no other trace.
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

        // `ResendSVC` exists only in VR_INC_RESEND.tla; this spec removed
        // it along with `rep_sent_svc`.
        other => Err(err(format!(
            "no recovery rule for this action; add one to `recover` if {other} \
             was added to the spec"
        ))),
    }
}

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
        log: log_from_tla(m.field("log"), 1, action)?,
        last_normal_vn: field_u64(m, "last_normal_vn", action)?,
        op_number: field_u64(m, "op_number", action)?,
        commit_number: field_u64(m, "commit_number", action)?,
        source: field_u32(m, "source", action)?,
    })
}

fn sv_from_tla(m: &TlaValue, action: &str) -> Result<StartViewMsg<Op>, RecoverError> {
    Ok(StartViewMsg {
        view_number: field_u64(m, "view_number", action)?,
        log: log_from_tla(m.field("log"), 1, action)?,
        op_number: field_u64(m, "op_number", action)?,
        commit_number: field_u64(m, "commit_number", action)?,
        source: field_u32(m, "source", action)?,
    })
}

fn new_state_from_tla(m: &TlaValue, action: &str) -> Result<NewStateMsg<Op>, RecoverError> {
    let first_op = field_u64(m, "first_op", action)?;
    Ok(NewStateMsg {
        view_number: field_u64(m, "view_number", action)?,
        log: log_from_tla(m.field("log"), first_op, action)?,
        first_op,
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
        message: LogEntry {
            operation: operation_of(entry, action)?,
        },
        op_number: field_u64(m, "op_number", action)?,
        commit_number: field_u64(m, "commit_number", action)?,
        source: field_u32(m, "source", action)?,
    })
}

/// Reads a log, which TLC prints in one of two shapes depending on where
/// its domain starts.
///
/// `rep_log`, and the `log` carried by `DoViewChange` and `StartView`, are
/// sequences (domain `1..n`) and print as `<<e1, e2>>`. But `NewState`'s is
/// built as
///
/// ```tla
/// log |-> [on \in m.op_number+1..rep_op_number[r] |-> rep_log[r][on]]
/// ```
///
/// — a function whose domain starts at `first_op`, which TLC prints as
/// `(3 :> [operation |-> v1] @@ 4 :> [operation |-> v2])` whenever
/// `first_op > 1`. Both are accepted, and the result is a `Vec` indexed
/// from `first_op`, which is how [`NewStateMsg::log`] is defined.
fn log_from_tla(
    v: Option<&TlaValue>,
    first_op: OpNumber,
    action: &str,
) -> Result<Vec<LogEntry<Op>>, RecoverError> {
    let err = |reason: String| RecoverError {
        action: action.into(),
        reason,
    };
    let v = v.ok_or_else(|| err("`log` is missing".into()))?;
    match v {
        TlaValue::Tuple(items) => items
            .iter()
            .map(|e| {
                Ok(LogEntry {
                    operation: operation_of(e, action)?,
                })
            })
            .collect(),
        TlaValue::Function(map) => {
            // Sort by op number so the Vec is in log order, then check the
            // domain really is the contiguous run the message claims.
            let mut entries: Vec<(i64, &TlaValue)> = map
                .iter()
                .map(|(k, val)| {
                    k.as_int()
                        .map(|i| (i, val))
                        .ok_or_else(|| err(format!("log key is not an integer: {k}")))
                })
                .collect::<Result<_, _>>()?;
            entries.sort_by_key(|(i, _)| *i);
            for (offset, (index, _)) in entries.iter().enumerate() {
                let expected = first_op as i64 + offset as i64;
                if *index != expected {
                    return Err(err(format!(
                        "log domain is not contiguous from first_op {first_op}: \
                         expected {expected}, found {index}"
                    )));
                }
            }
            entries
                .into_iter()
                .map(|(_, e)| {
                    Ok(LogEntry {
                        operation: operation_of(e, action)?,
                    })
                })
                .collect()
        }
        other => Err(err(format!(
            "`log` is neither a sequence nor a function: {other}"
        ))),
    }
}

/// `LogEntryType == [operation: Values]`. One field — this spec's log
/// entries carry no `view_number` and no `client_id`, so unlike the
/// view-change target there is nothing for the abstraction function to
/// project away, and the comparison covers every field the port stores.
fn operation_of(v: &TlaValue, action: &str) -> Result<Op, RecoverError> {
    v.field("operation")
        .and_then(TlaValue::as_name)
        .map(ToString::to_string)
        .ok_or_else(|| RecoverError {
            action: action.into(),
            reason: format!("log entry has no `operation`: {v}"),
        })
}

/// Every action name the recovery table handles, for reporting coverage
/// gaps against a generated suite.
pub fn known_actions() -> BTreeMap<&'static str, ()> {
    [
        "ReceiveClientRequest",
        "ReceivePrepareMsg",
        "ReceivePrepareOkMsg",
        "ExecuteOp",
        "SendGetState",
        "ReceiveGetState",
        "ReceiveNewState",
        "TimerSendSVC",
        "ReceiveHigherSVC",
        "ReceiveMatchingSVC",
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
    use crate::tla::parse_value;

    /// `NewState`'s log is a function over `first_op..op_number`, not a
    /// sequence, whenever the transfer does not start at op 1.
    #[test]
    fn reads_a_new_state_log_printed_as_an_offset_function() {
        let v = parse_value("(3 :> [operation |-> v1] @@ 4 :> [operation |-> v2])").unwrap();
        let log = log_from_tla(Some(&v), 3, "ReceiveNewState").unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].operation, "v1");
        assert_eq!(log[1].operation, "v2");
    }

    /// And as an ordinary sequence when it does start at 1.
    #[test]
    fn reads_a_log_printed_as_a_sequence() {
        let v = parse_value("<<[operation |-> v1], [operation |-> v2]>>").unwrap();
        let log = log_from_tla(Some(&v), 1, "ReceiveNewState").unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[1].operation, "v2");
    }

    #[test]
    fn rejects_a_log_whose_domain_does_not_match_first_op() {
        let v = parse_value("(3 :> [operation |-> v1] @@ 5 :> [operation |-> v2])").unwrap();
        let err = log_from_tla(Some(&v), 3, "ReceiveNewState").unwrap_err();
        assert!(err.reason.contains("not contiguous"), "{err}");
    }

    #[test]
    fn an_action_only_in_the_other_spec_has_no_rule_here() {
        let a = crate::tla::parse_state("/\\ messages = <<>>\\n/\\ rep_view_number = <<1, 1, 1>>")
            .unwrap();
        let err = recover("ResendSVC", &a, &a).unwrap_err();
        assert!(err.reason.contains("no recovery rule"), "{err}");
    }
}
