use std::collections::{HashMap, VecDeque};

use tracing::trace;

use crate::types::{Commit, Event, Message, Prepare, PrepareOk, Reply, Request};

enum Status {
    Normal,
    ViewChange,
    Recovering,
}

enum Kind {
    Primary,
    Backup,
}

struct Replica {
    id: u64,
    peer_ids: Vec<u64>,
    status: Status,
    kind: Kind,

    view: u64,
    op: u64,
    commit: u64,
    // Maybe switch to `Vec` for the sake of presentation.
    log: VecDeque<(u64, Request)>,
    client_table: HashMap<u64, Reply>,
    events: Vec<Event>,
}

impl Replica {
    fn new(id: u64, peer_ids: Vec<u64>) -> Replica {
        Replica {
            id,
            peer_ids,
            status: Status::Normal,
            kind: Kind::Backup,
            view: 0,
            op: 0,
            commit: 0,
            log: VecDeque::with_capacity(16),
            client_table: HashMap::with_capacity(16),
            events: Vec::with_capacity(16),
        }
    }

    fn on_message(&mut self, msg: Message) {
        match msg {
            Message::Request(m) => self.on_request(m),
            Message::Prepare(m) => self.on_prepare(m),
            Message::PrepareOk(m) => self.on_prepare_ok(m),
            Message::Reply(m) => self.on_reply(m),
            Message::Commit(m) => self.on_commit(m),
        }
    }

    fn on_request(&mut self, request: Request) {
        if !self.is_primary() {
            return;
        }
        if let Some(reply) = self.client_table.get(&request.client_id) {
            if request.id < reply.request_id {
                trace!("invalid id for client request: {}", request.id);
                return;
            }
            if request.id == reply.request_id {
                self.events.push({
                    let reply = Message::Reply(reply.clone());
                    Event::Send(request.client_id, reply)
                });
            }
        } else {
            self.op += 1;
            self.log.push_back((self.op, request.clone()));

            let prepare = Prepare {
                view_id: self.view,
                request: request.clone(),
                op_id: self.op,
                commit_id: self.commit,
            };

            for peer_id in &self.peer_ids {
                trace!(peer_id, "sending Prepare message");
                self.events.push({
                    let msg = Message::Prepare(prepare.clone());
                    Event::Send(*peer_id, msg)
                });
            }
        }
    }

    fn on_prepare(&mut self, msg: Prepare) {}

    fn on_prepare_ok(&mut self, msg: PrepareOk) {}

    fn on_reply(&mut self, msg: Reply) {}

    fn on_commit(&mut self, msg: Commit) {}
}

impl Replica {
    fn is_primary(&self) -> bool {
        matches!(self.kind, Kind::Primary)
    }
}
