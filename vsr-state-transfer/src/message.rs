//! Wire messages for `VR_STATE_TRANSFER.tla`: the familiar five, reshaped
//! for this spec's single-field `LogEntry`, plus `GetStateMsg` and
//! `NewStateMsg`.
//!
//! As in `vsr-view-change`'s message module, the spec's `dest` field is
//! dropped: a TLA+
//! message is a *key* into the global `messages` bag, so `dest` is part of
//! its identity, whereas a [`crate::transport::Transport`] send already
//! targets exactly one destination. `source` is retained, since receivers
//! genuinely read it.
//!
//! # `AnyDest`, and why `GetState` is broadcast
//!
//! `GetState` is the one message the spec does not address to a specific
//! replica. `SendGetState` sets `dest |-> AnyDest`, and `ReceivableMsg`
//! extends delivery accordingly:
//!
//! ```tla
//! ReceivableMsg(m, type, r) ==
//!     /\ m.type = type
//!     /\ \/ m.dest = r
//!        \/ /\ m.dest = AnyDest
//!           /\ m.source # r
//!     /\ messages[m] > 0
//! ```
//!
//! so a single bag entry may be claimed by whichever *one* non-sender
//! replica the model checker picks. The spec states plainly why this
//! exists — it is a modeling device, not protocol:
//!
//! > The GetState message is sent to AnyDest which is a trick to avoid the
//! > need for resends (and thus much longer histories) when a subset of
//! > other replicas are unavailable.
//!
//! A point-to-point transport has no "leave it unaddressed and let the
//! network choose" primitive, so this port does what that comment says the
//! alternative is: send to every peer. This is the mechanism `AnyDest`
//! abbreviates, not a workaround layered over it. The extra replies it can
//! produce are provably inert: this crate's `ReceiveNewState` handler
//! requires `status = StateTransfer`, and the first accepted reply sets
//! `status = Normal` *and* raises `view_number` to the reply's
//! `view_number`, after which every sibling reply fails the strict
//! `m.view_number > View(r)` guard permanently. Consequently [`GetStateMsg`]
//! carries no `dest` field — with broadcasting there is nothing left for it
//! to denote.
//!
//! `SendOnce` (rather than `Send`) in `SendGetState` exists, per the spec,
//! "to avoid the need for an extra variable used to disable the action once
//! the message is sent". It needs no counterpart here: `SendGetState` sets
//! `rep_status[r] = StateTransfer`, which falsifies its own
//! `IsNormalBackup(r)` guard, so the action cannot re-fire regardless.
//!
//! # A defect in the spec's type declaration
//!
//! `GetStateMsgType` declares `[type, view_number, dest, source]` — with no
//! `op_number` field — yet `SendGetState` constructs the message with
//! `op_number |-> rep_commit_number[r]`, and `ReceiveGetState` reads
//! `m.op_number` in both its guard and its reply. The record the actions
//! actually build is authoritative (the `*MsgType` definitions are unused
//! documentation in this spec — nothing constrains messages to them), so
//! [`GetStateMsg`] carries `op_number`. Omitting it would make
//! `ReceiveGetState` unimplementable.

use crate::types::{CommitNumber, LogEntry, OpNumber, ReplicaId, ViewNumber};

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

/// `GetStateMsgType`, plus the `op_number` the actions actually send and
/// minus `dest` — see the module doc for both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetStateMsg {
    pub view_number: ViewNumber,
    /// `rep_commit_number[r]` of the requester: "send me everything after
    /// this". Note this is the requester's *commit* number, not its op
    /// number — uncommitted tail entries are deliberately re-fetched,
    /// since they may be stale.
    pub op_number: OpNumber,
    pub source: ReplicaId,
}

/// `NewStateMsgType`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewStateMsg<Op> {
    pub view_number: ViewNumber,
    /// Entries `first_op ..= op_number` inclusive. The spec builds this as
    /// a function over that exact index range; a `Vec` here is 0-based over
    /// the same span, indexed as `log[on - first_op]`.
    pub log: Vec<LogEntry<Op>>,
    pub first_op: OpNumber,
    pub op_number: OpNumber,
    pub commit_number: CommitNumber,
    pub source: ReplicaId,
}

/// The union of all seven message types: the domain of this spec's
/// `messages` bag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message<Op> {
    Prepare(PrepareMsg<Op>),
    PrepareOk(PrepareOkMsg),
    StartViewChange(StartViewChangeMsg),
    DoViewChange(DoViewChangeMsg<Op>),
    StartView(StartViewMsg<Op>),
    GetState(GetStateMsg),
    NewState(NewStateMsg<Op>),
}

impl<Op> Message<Op> {
    pub fn source(&self) -> ReplicaId {
        match self {
            Message::Prepare(m) => m.source,
            Message::PrepareOk(m) => m.source,
            Message::StartViewChange(m) => m.source,
            Message::DoViewChange(m) => m.source,
            Message::StartView(m) => m.source,
            Message::GetState(m) => m.source,
            Message::NewState(m) => m.source,
        }
    }

    pub fn view_number(&self) -> ViewNumber {
        match self {
            Message::Prepare(m) => m.view_number,
            Message::PrepareOk(m) => m.view_number,
            Message::StartViewChange(m) => m.view_number,
            Message::DoViewChange(m) => m.view_number,
            Message::StartView(m) => m.view_number,
            Message::GetState(m) => m.view_number,
            Message::NewState(m) => m.view_number,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Message::Prepare(_) => "Prepare",
            Message::PrepareOk(_) => "PrepareOk",
            Message::StartViewChange(_) => "StartViewChange",
            Message::DoViewChange(_) => "DoViewChange",
            Message::StartView(_) => "StartView",
            Message::GetState(_) => "GetState",
            Message::NewState(_) => "NewState",
        }
    }
}
