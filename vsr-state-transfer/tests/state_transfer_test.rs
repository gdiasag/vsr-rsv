//! Scenario tests for the `VR_STATE_TRANSFER.tla` port.
//!
//! Each test asserts this spec's declared safety invariants
//! (`NoLogDivergence`, `CommitNumberNeverHigherThanOpNumber`) after every
//! step, in addition to the scenario-specific expectations. As noted in
//! `MAPPING.md` §5, this is evidence about particular executions, not the
//! exhaustive guarantee TLC provides for the spec itself.

use vsr_state_transfer::harness::{acknowledged_write_on_majority, in_state_transfer, Cluster};
use vsr_state_transfer::Status;

/// Baseline: normal-case replication still works in this spec's variant
/// (`IsNormalPrimary`/`IsNormalBackup` guards, `>`-based `PrepareOk`).
#[test]
fn normal_operation_replicates_and_commits() {
    let mut cluster: Cluster<&'static str> = Cluster::new(3);

    assert!(cluster.client_request(1, "op1"));
    cluster.drain();
    cluster.advance_all_commits();
    cluster.drain();

    cluster.check_invariants().unwrap();
    assert!(acknowledged_write_on_majority(&cluster.replicas, 1).is_ok());
    assert_eq!(cluster.replicas[&1].commit_number, 1);
    for r in cluster.replicas.values() {
        assert_eq!(r.log.len(), 1, "replica {} should hold the op", r.id);
    }
}

/// The full state transfer path.
///
/// A backup is isolated while the cluster advances and changes view. When
/// it returns, the first `Prepare` it sees is from a higher view with a
/// multi-op gap, which triggers `SendGetState` rather than
/// `ReceivePrepareMsg`. It must end up fully caught up, in the new view,
/// back in `Normal` status.
#[test]
fn lagging_backup_catches_up_via_state_transfer() {
    let mut cluster: Cluster<&'static str> = Cluster::new(3);

    // Replica 1 is primary of view 1. Commit one op with everyone present.
    assert!(cluster.client_request(1, "op1"));
    cluster.drain();
    cluster.advance_all_commits();
    cluster.drain();
    cluster.check_invariants().unwrap();

    // Isolate replica 3, then advance the cluster past it.
    cluster.partition(&[3]);
    assert!(cluster.client_request(1, "op2"));
    cluster.drain();
    cluster.advance_all_commits();
    cluster.drain();
    assert!(cluster.client_request(1, "op3"));
    cluster.drain();
    cluster.advance_all_commits();
    cluster.drain();
    cluster.check_invariants().unwrap();

    assert_eq!(cluster.replicas[&3].op_number, 1, "replica 3 is behind");
    assert_eq!(cluster.replicas[&1].op_number, 3);

    // Force a view change to view 2 (Primary(2) = 2) while 3 is isolated.
    assert!(cluster.timer_start_view_change(2));
    cluster.drain();
    cluster.check_invariants().unwrap();

    assert_eq!(cluster.replicas[&2].view_number, 2);
    assert_eq!(
        cluster.replicas[&2].status,
        Status::Normal,
        "SendSV completed"
    );
    assert_eq!(cluster.replicas[&1].view_number, 2);
    assert_eq!(cluster.replicas[&3].view_number, 1, "still isolated");

    // Heal the partition. The new primary accepts a client request; the
    // resulting Prepare is the first thing replica 3 hears from view 2.
    cluster.heal();
    assert!(cluster.client_request(2, "op4"));
    cluster.drain();
    cluster.advance_all_commits();
    cluster.drain();
    cluster.check_invariants().unwrap();

    let r3 = &cluster.replicas[&3];
    assert_eq!(r3.status, Status::Normal, "state transfer finished");
    assert_eq!(r3.view_number, 2, "adopted the view from NewState");
    assert!(
        r3.op_number >= 3,
        "caught up past the gap, got {}",
        r3.op_number
    );
    assert!(!in_state_transfer(&cluster, 3));

    // Prefixes must agree with the primary.
    let primary_log = &cluster.replicas[&2].log;
    for (i, entry) in r3.log.iter().enumerate() {
        assert_eq!(
            entry, &primary_log[i],
            "replica 3 log diverges from primary at index {i}"
        );
    }
}

/// `SendGetState` must not advance the view, and must not consume the
/// `Prepare` that triggered it — the spec's `UNCHANGED` list excludes
/// `messages`, and its comment warns that adopting the view early would let
/// a `StartView` or `NewState` "overwrite data that would lead to data
/// loss".
#[test]
fn send_get_state_holds_view_and_retains_the_trigger() {
    let mut cluster: Cluster<&'static str> = Cluster::new(3);

    cluster.partition(&[3]);
    for op in ["op1", "op2", "op3"] {
        assert!(cluster.client_request(1, op));
        cluster.drain();
        cluster.advance_all_commits();
        cluster.drain();
    }
    assert!(cluster.timer_start_view_change(2));
    cluster.drain();

    // Deliver only the triggering Prepare to replica 3, with the other two
    // replicas unable to answer the GetState.
    cluster.heal();
    cluster.partition(&[1, 2]);
    assert!(cluster.client_request(2, "op4"));
    cluster.drain();

    let r3 = &cluster.replicas[&3];
    assert_eq!(r3.status, Status::StateTransfer, "entered state transfer");
    assert_eq!(r3.view_number, 1, "view is NOT advanced by SendGetState");
    assert_eq!(r3.op_number, 0, "no log change yet");
    assert!(
        r3.deferred_len() >= 1,
        "the triggering Prepare stays retained, as the spec never discards it"
    );
    cluster.check_invariants().unwrap();
}

/// `CommitNumberNeverHigherThanOpNumber` is the invariant most exposed by
/// state transfer, since `ReceiveNewState` assigns `rep_op_number` and
/// `rep_commit_number` together from a peer. Exercise it across a run that
/// mixes lag, a view change, and a transfer.
#[test]
fn commit_number_never_exceeds_op_number_across_transfer() {
    let mut cluster: Cluster<&'static str> = Cluster::new(3);

    cluster.partition(&[3]);
    for op in ["a", "b"] {
        assert!(cluster.client_request(1, op));
        cluster.drain();
        cluster.advance_all_commits();
        cluster.drain();
        cluster.check_invariants().unwrap();
    }

    assert!(cluster.timer_start_view_change(2));
    cluster.drain();
    cluster.check_invariants().unwrap();

    cluster.heal();
    assert!(cluster.client_request(2, "c"));
    cluster.drain();
    cluster.advance_all_commits();
    cluster.drain();
    cluster.check_invariants().unwrap();

    for r in cluster.replicas.values() {
        assert!(
            r.commit_number <= r.op_number,
            "replica {} violated the invariant",
            r.id
        );
    }
}

/// A view change and a state transfer must not interleave destructively:
/// `TimerSendSVC` has no status guard in this spec, so it can pre-empt an
/// in-flight `StateTransfer`. Verify the replica ends in a coherent state
/// rather than stuck.
#[test]
fn timer_view_change_preempts_in_flight_state_transfer() {
    let mut cluster: Cluster<&'static str> = Cluster::new(3);

    cluster.partition(&[3]);
    for op in ["a", "b", "c"] {
        assert!(cluster.client_request(1, op));
        cluster.drain();
        cluster.advance_all_commits();
        cluster.drain();
    }
    assert!(cluster.timer_start_view_change(2));
    cluster.drain();

    // Put replica 3 into StateTransfer with nobody able to answer.
    cluster.heal();
    cluster.partition(&[1, 2]);
    assert!(cluster.client_request(2, "d"));
    cluster.drain();
    assert_eq!(cluster.replicas[&3].status, Status::StateTransfer);

    // Its timer now fires, pre-empting the transfer.
    assert!(cluster.timer_start_view_change(3));
    assert_eq!(cluster.replicas[&3].status, Status::ViewChange);
    assert_eq!(
        cluster.replicas[&3].view_number, 2,
        "timer increments from view 1 to 2"
    );
    cluster.check_invariants().unwrap();

    cluster.heal();
    cluster.drain();
    cluster.check_invariants().unwrap();
}
