//! Wire messages, mapped from the spec's five `*MsgType` definitions.
//!
//! ## A structural difference worth flagging up front
//!
//! Every TLA+ message type carries both `dest` and `source` fields, because
//! in the spec a "message" is really a *key* into the global `messages`
//! bag (`messages : Message -> Nat`, a delivery-count map) — `dest` is part
//! of that identity, not just routing metadata; two otherwise-identical
//! messages to different destinations are different keys, which is how the
//! spec independently tracks and re-delivers per-destination copies of a
//! broadcast (see `BroadcastFunc`).
//!
//! In Rust there is no global message bag: a [`crate::transport::Transport`]
//! delivers a message to exactly one destination by construction (its `to`
//! argument), so `dest` would be redundant and is dropped. `source` is
//! retained because receivers genuinely need it (e.g. to reply to a
//! `Prepare` with a `PrepareOk` addressed back to the sender).

use crate::types::{
    ClientId, CommitNumber, LogEntry, OpNumber, ReplicaId, RequestNumber, ViewNumber,
};

/// `PrepareMsgType`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrepareMsg<Op> {
    pub view_number: ViewNumber,
    pub message: LogEntry<Op>,
    pub op_number: OpNumber,
    pub commit_number: CommitNumber,
    pub source: ReplicaId,
}

/// `PrepareOkMsgType`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrepareOkMsg {
    pub view_number: ViewNumber,
    pub op_number: OpNumber,
    pub source: ReplicaId,
}

/// `StartViewChangeMsgType`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartViewChangeMsg {
    pub view_number: ViewNumber,
    pub source: ReplicaId,
}

/// `DoViewChangeMsgType`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoViewChangeMsg<Op> {
    pub view_number: ViewNumber,
    pub log: Vec<LogEntry<Op>>,
    pub last_normal_vn: ViewNumber,
    pub op_number: OpNumber,
    pub commit_number: CommitNumber,
    pub source: ReplicaId,
}

/// `StartViewMsgType`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartViewMsg<Op> {
    pub view_number: ViewNumber,
    pub log: Vec<LogEntry<Op>>,
    pub op_number: OpNumber,
    pub commit_number: CommitNumber,
    pub source: ReplicaId,
}

/// The union of all five message types, i.e. the spec's implicit `Message`
/// type (the domain of the `messages` bag function).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message<Op> {
    Prepare(PrepareMsg<Op>),
    PrepareOk(PrepareOkMsg),
    StartViewChange(StartViewChangeMsg),
    DoViewChange(DoViewChangeMsg<Op>),
    StartView(StartViewMsg<Op>),
}

impl<Op> Message<Op> {
    pub fn source(&self) -> ReplicaId {
        match self {
            Message::Prepare(m) => m.source,
            Message::PrepareOk(m) => m.source,
            Message::StartViewChange(m) => m.source,
            Message::DoViewChange(m) => m.source,
            Message::StartView(m) => m.source,
        }
    }

    pub fn view_number(&self) -> ViewNumber {
        match self {
            Message::Prepare(m) => m.view_number,
            Message::PrepareOk(m) => m.view_number,
            Message::StartViewChange(m) => m.view_number,
            Message::DoViewChange(m) => m.view_number,
            Message::StartView(m) => m.view_number,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Message::Prepare(_) => "Prepare",
            Message::PrepareOk(_) => "PrepareOk",
            Message::StartViewChange(_) => "StartViewChange",
            Message::DoViewChange(_) => "DoViewChange",
            Message::StartView(_) => "StartView",
        }
    }
}

/// Convenience alias used by client-facing code that never needs
/// `client_id`/`request_number` beyond what [`LogEntry`] already provides.
pub type ClientRequestId = (ClientId, RequestNumber);
