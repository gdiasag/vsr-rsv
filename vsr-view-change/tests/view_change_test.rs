use vsr_view_change::harness::{
    acknowledged_write_on_majority, no_log_divergence,
    no_replica_more_than_one_view_ahead_of_majority, Cluster,
};
use vsr_view_change::message::{PrepareMsg, PrepareOkMsg};
use vsr_view_change::transport::RecordingTransport;
use vsr_view_change::{LogEntry, Message, OpNumber, Replica, ReplicaId, Status};

/// Normal-case replication: a client request reaches the primary, is
/// prepared on backups, and commits on a majority. Exercises
/// `ReceiveClientRequest` -> `ReceivePrepareMsg` -> `ReceivePrepareOkMsg`
/// -> `ExecuteOp`.
#[test]
fn client_request_commits_and_replicates() {
    let mut cluster: Cluster<&'static str> = Cluster::new(3);
    let primary_id: ReplicaId = 1;

    let ok = cluster.client_request(primary_id, 42, 1, "set x=1");
    assert!(ok);

    cluster.drain();
    cluster.advance_all_commits();
    cluster.drain();

    let committed = acknowledged_write_on_majority(&cluster.replicas, 1);
    assert!(committed.is_ok(), "{:?}", committed);
    assert!(no_log_divergence(&cluster.replicas).is_ok());

    let primary = &cluster.replicas[&primary_id];
    assert_eq!(primary.commit_number, 1);
    for r in cluster.replicas.values() {
        assert_eq!(
            r.log.len(),
            1,
            "replica {} should have replicated the op",
            r.id
        );
    }
}

/// A view change: a backup's timer fires (simulating a presumed-dead
/// primary), StartViewChange/DoViewChange/StartView run their course, and
/// the new primary can serve a client request afterwards. Exercises
/// `TimerSendSVC` -> `ReceiveHigherSVC`/`ReceiveMatchingSVC` -> `SendDVC`
/// -> `SendSV` -> `ReceiveSV`.
#[test]
fn view_change_elects_new_primary_and_continues_service() {
    let mut cluster: Cluster<&'static str> = Cluster::new(3);

    // Backup 2 times out waiting on the primary (replica 1) and starts a
    // view change. Backup 3 will pick it up via ReceiveHigherSVC.
    let fired = cluster.timer_start_view_change(2);
    assert!(fired);
    assert_eq!(cluster.replicas[&2].status, Status::ViewChange);
    assert_eq!(cluster.replicas[&2].view_number, 2);

    cluster.drain();
    assert!(no_replica_more_than_one_view_ahead_of_majority(&cluster.replicas).is_ok());

    let new_primary_id = cluster.replicas[&2].primary();
    assert_eq!(new_primary_id, 2, "Primary(2) = 1 + ((2-1) % 3) = 2");

    // All three replicas participate here; the down-primary case is
    // covered separately by `view_change_completes_with_the_primary_down`.
    assert_eq!(
        cluster.replicas[&2].status,
        Status::Normal,
        "new primary should have completed SendSV"
    );
    assert_eq!(
        cluster.replicas[&3].status,
        Status::Normal,
        "backup should have applied StartView"
    );
    assert_eq!(cluster.replicas[&2].view_number, 2);
    assert_eq!(cluster.replicas[&3].view_number, 2);

    // The new primary can now serve a client request.
    let ok = cluster.client_request(2, 7, 1, "set y=2");
    assert!(ok);
    cluster.drain();
    cluster.advance_all_commits();
    cluster.drain();

    assert!(no_log_divergence(&cluster.replicas).is_ok());
    assert_eq!(cluster.replicas[&2].commit_number, 1);
}

/// The case the protocol exists for: the primary is genuinely unreachable
/// and the surviving majority must still elect a new one.
///
/// Replica 1 is partitioned, replica 2's timer fires for view 2
/// (`Primary(2) = 2`), and `{2, 3}` is a majority at `f = 1`. The spec
/// completes this view change: `ReceiveHigherSVC` does
/// `DiscardAndBroadcast`, which leaves the triggering SVC in the bag at
/// count 0 — exactly what `SendDVC`'s query counts — so replica 3 reaches
/// SVC quorum from that one message and sends its `DoViewChange`.
#[test]
fn view_change_completes_with_the_primary_down() {
    let mut cluster: Cluster<&'static str> = Cluster::new(3);
    cluster.partition(&[1]);

    assert!(cluster.timer_start_view_change(2));
    cluster.drain();

    assert_eq!(
        cluster.replicas[&2].status,
        Status::Normal,
        "replica 2 should have gathered a DVC majority and assumed leadership"
    );
    assert_eq!(cluster.replicas[&3].status, Status::Normal);
    assert_eq!(cluster.replicas[&2].view_number, 2);
    assert_eq!(cluster.replicas[&3].view_number, 2);

    // And the new primary can serve requests with the old one still down.
    assert!(cluster.client_request(2, 7, 1, "set z=3"));
    cluster.drain();
    cluster.advance_all_commits();
    cluster.drain();
    assert_eq!(cluster.replicas[&2].commit_number, 1);
    assert!(no_log_divergence(&cluster.replicas).is_ok());
}

/// The bag retains a message no action is enabled for, and delivers it
/// once a guard becomes satisfiable. `ReceivePrepareMsg`'s comment says so
/// outright ("Any out-of-order messages can be buffered"), and its guard
/// `m.op_number = rep_op_number[r] + 1` is what does the buffering: a
/// `Prepare` that overtakes its predecessor is not delivered *yet*.
///
/// Delivering op 2 before op 1 must therefore end with both ops applied,
/// not with op 2 lost.
#[test]
fn a_prepare_that_overtakes_its_predecessor_is_retained_not_dropped() {
    let mut backup: Replica<&'static str> = Replica::new(2, 3, vec![1, 3]);
    let mut transport = RecordingTransport::new();

    let prepare = |op_number: OpNumber, operation: &'static str| {
        Message::Prepare(PrepareMsg {
            view_number: 1,
            message: LogEntry {
                view_number: 1,
                operation,
                client_id: 42,
                request_number: op_number,
            },
            op_number,
            commit_number: 0,
            source: 1,
        })
    };

    // Op 2 arrives first: no action is enabled for it.
    backup.handle_message(&mut transport, prepare(2, "second"));
    assert_eq!(backup.op_number, 0, "op 2 cannot be applied out of order");
    assert_eq!(backup.deferred_len(), 1, "but it must be retained");

    // Op 1 closes the gap, and op 2 is re-offered and applied.
    backup.handle_message(&mut transport, prepare(1, "first"));
    assert_eq!(backup.op_number, 2, "both ops applied");
    assert_eq!(backup.deferred_len(), 0);
    assert_eq!(
        backup.log.iter().map(|e| e.operation).collect::<Vec<_>>(),
        vec!["first", "second"]
    );

    // Both PrepareOks went back to the primary, in op order.
    let acks: Vec<OpNumber> = transport
        .sent
        .iter()
        .filter_map(|(to, msg)| match msg {
            Message::PrepareOk(m) if *to == 1 => Some(m.op_number),
            _ => None,
        })
        .collect();
    assert_eq!(acks, vec![1, 2]);
}

/// The same retention argument for `PrepareOk`. This spec's guard is the
/// strict successor `m.op_number = rep_peer_op_number[r][m.source] + 1`
/// (`VR_STATE_TRANSFER.tla` later relaxes it to `>`), so an ack that
/// overtakes its predecessor is held, not discarded, and the primary must
/// still reach a commit once the earlier ack lands.
#[test]
fn a_prepare_ok_that_overtakes_its_predecessor_is_retained_not_dropped() {
    let mut primary: Replica<&'static str> = Replica::new(1, 3, vec![2, 3]);
    let mut transport = RecordingTransport::new();

    assert!(primary.on_client_request(&mut transport, 42, 1, "op1"));
    assert!(primary.on_client_request(&mut transport, 42, 2, "op2"));

    let ack = |op_number: OpNumber| {
        Message::PrepareOk(PrepareOkMsg {
            view_number: 1,
            op_number,
            source: 2,
        })
    };

    primary.handle_message(&mut transport, ack(2));
    assert_eq!(primary.peer_op_number.get(&2), None, "out of order");
    assert_eq!(primary.deferred_len(), 1, "retained, not dropped");

    primary.handle_message(&mut transport, ack(1));
    assert_eq!(
        primary.peer_op_number.get(&2),
        Some(&2),
        "the held ack was re-offered and applied"
    );
    assert_eq!(primary.deferred_len(), 0);
    assert_eq!(primary.advance_commit().len(), 2, "both ops commit");
}
