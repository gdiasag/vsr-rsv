use std::collections::{HashMap, VecDeque};

use tracing::trace;

use crate::types::{
    Commit, Event, Kind, Message, NewState, Prepare, PrepareOk, Reply, Request,
    StateTransferRequest, Status,
};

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

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Send(_, msg) => match msg {
                Message::Request(m) => self.on_request(m),
                Message::Prepare(m) => self.on_prepare(m),
                Message::PrepareOk(m) => self.on_prepare_ok(m),
                Message::Commit(m) => self.on_commit(m),
                Message::NewState(m) => self.on_new_state(m),
                // Replies are only ever sent to clients.
                _ => unreachable!(),
            },
            Event::StateTransfer(src, ctx) => self.on_state_transfer(src, ctx),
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
            } else if request.id == reply.request_id {
                self.events.push({
                    let reply = Message::Reply(reply.clone());
                    Event::Send(request.client_id, reply)
                });
                return;
            }
        };
        self.op += 1;
        self.log.push_back((self.op, request.clone()));

        let prepare = Prepare {
            request,
            view: self.view,
            op: self.op,
            commit: self.commit,
        };

        for peer_id in &self.peer_ids {
            trace!(peer_id, "sending Prepare message");
            self.events.push({
                let msg = Message::Prepare(prepare.clone());
                Event::Send(*peer_id, msg)
            });
        }
    }

    fn on_prepare(&mut self, prepare: Prepare) {
        // Replicas only process normal protocol messages containing a view and
        // op number that matches the one they know. If the sender is behind,
        // the receiver drops the message. If the sender is ahead, the replica
        // performs a state transfer.
        if prepare.view < self.view {
            return;
        }
        if !self.has_latest_state(prepare.view, prepare.op) {
            self.request_state_transfer(prepare.view);
        }
    }

    fn on_prepare_ok(&mut self, msg: PrepareOk) {}

    fn on_reply(&mut self, msg: Reply) {}

    fn on_commit(&mut self, msg: Commit) {}

    fn on_state_transfer(&mut self, src: u64, request: StateTransferRequest) {
        if self.status != Status::Normal || self.view != request.view {
            return;
        }

        let missing_logs: VecDeque<_> = self
            .log
            .iter()
            .filter(|(op, _)| *op > request.op)
            .cloned()
            .collect();

        let reply = NewState {
            missing_logs,
            view: self.view,
            op: self.op,
            commit: self.commit,
        };

        self.events.push(Event::Send(src, Message::NewState(reply)));
    }

    fn on_new_state(&mut self, state: NewState) {
        self.status = Status::Normal;
        self.view = state.view;
        self.op = state.op;
        self.commit = state.commit;

        self.log.extend(state.missing_logs);
    }

    fn request_state_transfer(&mut self, view: u64) {
        self.status = Status::Updating;
        // A node may have gotten behind others if it is missing requests in its
        // *current view*, or has encountered a later one. In the former, it only
        // needs to learn about requests after its op number. In the latter it
        // needs to learn the ones after the latest committed request in its log.
        if self.view < view {
            self.op = self.commit;

            self.log.retain(|(op, _)| *op > self.op);
        }
        let request = StateTransferRequest {
            view: self.view,
            op: self.op,
        };

        self.events.push(Event::StateTransfer(self.id, request));
    }
}

impl Replica {
    fn has_latest_state(&self, view: u64, op: u64) -> bool {
        assert_eq!(self.status, Status::Normal);

        self.view == view && self.op == op
    }

    fn is_primary(&self) -> bool {
        matches!(self.kind, Kind::Primary)
    }
}
