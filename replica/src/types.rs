use std::collections::VecDeque;

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Normal,
    ViewChange,
    StateTransfer,
    Recovery,
}

pub enum Event {
    Send(u64, Message),
    StartViewChange(u64),
    GetState(u64, GetStateRequest),
}

pub enum Message {
    Request(Request),
    Prepare(Prepare),
    PrepareOk(PrepareOk),
    Commit(Commit),
    Reply(Reply),
    NewState(NewState),
}

#[derive(Copy, Clone, Debug)]
pub struct Request {
    pub id: u64,
    pub operation: &'static str,
    pub client_id: u64,
}

#[derive(Copy, Clone, Debug)]
pub struct Prepare {
    pub request: Request,
    pub view: u64,
    pub op: u64,
    pub commit: u64,
}

pub struct PrepareOk {
    backup: u64,
    view: u64,
    op: u64,
}

#[derive(Copy, Clone, Debug)]
pub struct Reply {
    pub client_id: u64,
    pub request_id: u64,
    pub view: u64,
    pub result: &'static str,
}

pub struct Commit {
    commit: u64,
    view: u64,
}

pub struct NewState {
    pub missing_logs: Vec<Request>,
    pub view: u64,
    pub op: u64,
    pub commit: u64,
}

pub struct GetStateRequest {
    /// Sender view number.
    pub view: u64,
    /// Sender operation number.
    pub op: u64,
}
