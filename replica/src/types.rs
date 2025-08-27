pub enum Event {
    Send(u64, Message),
}

pub enum Message {
    Request(Request),
    Prepare(Prepare),
    PrepareOk(PrepareOk),
    Reply(Reply),
    Commit(Commit),
}

/// An incoming request from a client.
#[derive(Copy, Clone, Debug)]
pub struct Request {
    pub id: u64,
    pub op: &'static str,
    pub client_id: u64,
}

#[derive(Copy, Clone, Debug)]
pub struct Prepare {
    pub view_id: u64,
    pub request: Request,
    // Identifier attributed to the request by the primary upon receiving.
    pub op_id: u64,
    pub commit_id: u64,
}

pub struct PrepareOk {
    backup_id: u64,
    view_id: u64,
    op_id: u64,
}

pub struct Commit {
    commit_id: u64,
    view_id: u64,
}

#[derive(Copy, Clone, Debug)]
pub struct Reply {
    pub client_id: u64,
    pub request_id: u64,
    pub view_id: u64,
    pub result: &'static str,
}
