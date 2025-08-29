use std::collections::{HashMap, VecDeque};

use tracing::trace;

use crate::{
    state_machine::StateMachine,
    types::{
        Commit, Event, GetStateRequest, Message, NewState, Prepare, PrepareOk, Reply, Request,
        Status,
    },
};

struct Replica {
    id: u64,
    peer_ids: Vec<u64>,

    status: Status,
    view: u64,
    /// Internal identifier for incoming requests.
    op: u64,
    /// Most recently committed [`Self::op`].
    commit: u64,
    /// Requests received so far.
    log: Vec<Request>,
    /// Replies for each client's latest [`Request`].
    client_table: HashMap<u64, Reply>,
    state_machine: Box<dyn StateMachine>,
    /// Used by the primary to manage [`PrepareOk`] messages for [`Self::op`],
    acks: HashMap<u64, usize>,
    /// Submission queue for every [`Event`] emitted by this replica.
    events: VecDeque<Event>,
}

impl Replica {
    pub fn new<S>(id: u64, peer_ids: Vec<u64>, state_machine: S) -> Self
    where
        S: StateMachine + 'static,
    {
        Self {
            id,
            peer_ids,
            status: Status::Normal,
            view: 0,
            op: 0,
            commit: 0,
            log: Vec::with_capacity(16),
            client_table: HashMap::with_capacity(16),
            state_machine: Box::new(state_machine),
            acks: HashMap::with_capacity(16),
            events: VecDeque::with_capacity(16),
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Send(_dest, msg) => match msg {
                Message::Request(m) => self.on_request(m),
                Message::Prepare(m) => self.on_prepare(m),
                Message::PrepareOk(m) => self.on_prepare_ok(m),
                Message::Commit(m) => self.on_commit(m),
                Message::NewState(m) => self.on_new_state(m),
                // Replies are only ever sent to clients.
                _ => unreachable!(),
            },
            Event::StartViewChange(view) => self.on_start_view_change(view),
            Event::GetState(src, ctx) => self.on_get_state(src, ctx),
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
                self.events.push_back({
                    let reply = Message::Reply(reply.clone());
                    Event::Send(request.client_id, reply)
                });
                return;
            }
        };
        self.append_log_entry(request.clone());

        let prepare = Prepare {
            request,
            view: self.view,
            op: self.op,
            commit: self.commit,
        };

        for peer_id in &self.peer_ids {
            trace!(peer_id, "sending Prepare message");
            self.events.push_back({
                let msg = Message::Prepare(prepare.clone());
                Event::Send(*peer_id, msg)
            });
        }
    }

    fn on_prepare(&mut self, prepare: Prepare) {
        if self.status != Status::Normal {
            return;
        }
        // Replicas only process normal protocol messages containing a view and
        // op number that matches the one they know. If the sender is behind,
        // the receiver drops the message. If the sender is ahead, the replica
        // performs a state transfer.
        if prepare.view < self.view {
            return;
        }
        if !self.has_latest_state(prepare.view, prepare.op) {
            self.initiate_state_transfer(prepare.view);
            return;
        }
        // A backup *won't* accept prepares until it has entries for all earlier
        // requests in its log.
        assert_eq!(self.op + 1, prepare.op);
        // When a backup learns of a commit, it waits until it has the request
        // in its log and until it has executed all earlier operations.
        self.append_log_entry(prepare.request);

        for op in self.commit..prepare.commit {
            self.commit_op(op);
        }
        let prepare_ok = PrepareOk {
            backup: self.id,
            view: prepare.view,
            op: prepare.op,
        };
        // FIXME: Broadcasting for simplicity. should only be sent to primay.
        for peer_id in &self.peer_ids {
            trace!(peer_id, "sending PrepareOk message");
            self.events.push_back({
                let msg = Message::PrepareOk(prepare_ok.clone());
                Event::Send(*peer_id, msg)
            });
        }
    }

    fn on_prepare_ok(&mut self, prepare_ok: PrepareOk) {
        if self.status != Status::Normal || self.is_primary() {
            return;
        }
        assert_eq!(self.view, prepare_ok.view);
        // The call to `unwrap` here is safe since the primary always
        // acknowledges a request after receiving it.
        let acks = self.acks.get_mut(&prepare_ok.op).unwrap();
        *acks += 1;
        // If we have not received a quorum of `PrepareOk` messages, bail.
        if *acks < self.quorum() {
            return;
        }
        let reply = self.commit_op(prepare_ok.op);

        self.events
            .push_back(Event::Send(reply.client_id, Message::Reply(reply)));
    }

    fn on_commit(&mut self, commit: Commit) {
        if self.status != Status::Normal {
            return;
        }
        if commit.view < self.view {
            return;
        }
        if !self.has_latest_state(commit.view, commit.commit) {
            self.initiate_state_transfer(commit.view);
            return;
        }

        for op in self.commit..commit.commit {
            self.commit_op(op);
        }
    }

    fn on_start_view_change(&mut self, view: u64) {
        todo!()
    }

    fn on_get_state(&mut self, src: u64, request: GetStateRequest) {
        if self.status != Status::Normal || self.view != request.view {
            return;
        }
        let missing_logs = self.log[(request.op as usize)..].to_vec();

        let state = NewState {
            missing_logs,
            view: self.view,
            op: self.op,
            commit: self.commit,
        };
        self.events
            .push_back(Event::Send(src, Message::NewState(state)));
    }

    fn on_new_state(&mut self, state: NewState) {
        // The replica may have already been updated.
        if self.status != Status::StateTransfer {
            return;
        }
        assert_eq!(self.view, state.view);

        for entry in state.missing_logs {
            self.append_log_entry(entry);
        }
        assert_eq!(self.op, state.op);

        self.status = Status::Normal;
        self.commit = state.commit;
    }

    fn initiate_state_transfer(&mut self, view: u64) {
        self.status = Status::StateTransfer;
        // A backup node may have gotten behind others in two cases:
        //
        // 1. If it is missing requests in its current view.
        // 2. If it encountered a later view.
        //
        // In the former, it needs to learn about requests after its op number.
        // In the latter, it needs to learn the ones after the latest committed
        // request in its log.
        if self.view < view {
            self.op = self.commit;

            self.log.truncate((self.op + 1) as usize);
        }
        let request = GetStateRequest {
            view: self.view,
            op: self.op,
        };
        self.events.push_back(Event::GetState(self.id, request));
    }

    /// Executes the operation by performing the up-call to the service code,
    /// increments [`Self::commit`] and updates the client's entry in
    /// [`Self::client_table`].
    fn commit_op(&mut self, op: u64) -> Reply {
        let &Request {
            id,
            operation,
            client_id,
        } = &self.log[op as usize];

        let result = self.state_machine.apply(operation);

        let reply = Reply {
            client_id,
            request_id: id,
            view: self.view,
            result,
        };
        self.client_table.insert(client_id, reply.clone());
        self.commit += 1;

        reply
    }
}

impl Replica {
    fn append_log_entry(&mut self, entry: Request) {
        self.log.push(entry);
        self.op += 1;
    }

    fn has_latest_state(&self, view: u64, op: u64) -> bool {
        assert_eq!(self.status, Status::Normal);

        self.view == view && (self.op + 1) == op
    }
    // TODO: A view does not correspond to which replica ID is currently the
    // primary. It is constantly incrementing, and can be used as an index to
    // the replica configuration (from the paper).
    fn is_primary(&self) -> bool {
        self.id == self.view
    }

    fn quorum(&self) -> usize {
        (self.peer_ids.len() / 2) + 1
    }
}
