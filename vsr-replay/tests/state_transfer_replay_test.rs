//! End-to-end replay of Mocket-generated test cases against
//! `vsr-state-transfer`.
//!
//! The fixture is a 90-path subset, cut by `scripts/make-fixture.py`, of a
//! real run of the pipeline on `VR_STATE_TRANSFER.tla` at
//! `ReplicaCount=3, Values={v1,v2}`, bounded by `--max-in-flight 7
//! --max-messages 16`. The full suite is 315,294 states / 698,777 paths /
//! 10,688,628 steps.
//!
//! Those bounds are not arbitrary. `SendGetState` needs a replica to be at
//! least two operations behind *and* to see a `Prepare` from a higher
//! view, so one replica has to sit out an entire view change — and every
//! message broadcast to it and never delivered stays permanently in
//! flight. Below an in-flight bound of six the branch is pruned before the
//! gap can open, and the sub-protocol is unreachable no matter how many
//! paths are generated. `STRATEGY.md` has the measurements.
//!
//! `make-fixture.py` orders candidate paths rarest-action-first, which is
//! why a subset this small still carries all sixteen complete transfers it
//! was asked for.

use std::path::{Path, PathBuf};

use vsr_replay::graph::Graph;
use vsr_replay::state_transfer::action::{known_actions, recover};
use vsr_replay::state_transfer::driver::{abstract_state, run_path, Outcome, World, COMPARED_VARS};

const REPLICA_COUNT: u32 = 3;
const END_ACTION: &str = "ReceiveNewState";

fn load() -> Graph {
    let dir: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    Graph::load(
        &dir.join("state_transfer.node"),
        &dir.join("state_transfer.edge"),
    )
    .expect("fixture should load")
}

/// The state labels of this spec parse too — including `NewState`'s log,
/// which TLC prints as a function over `first_op..op_number` rather than as
/// a sequence, a shape the other spec never produces.
#[test]
fn the_generated_files_parse() {
    let g = load();
    assert_eq!(g.paths.len(), 90);
    assert_eq!(g.states.len(), 150);
    assert_eq!(g.paths.iter().map(|p| p.len()).sum::<usize>(), 537);
    assert!(g.paths.iter().all(|p| g.state(&p.start).is_some()));
}

/// Every action's parameters are recoverable from the state diff alone.
/// Three of this spec's actions — `ReceiveMatchingSVC`,
/// `ReceiveMatchingDVC` and `ReceiveGetState` — change no `rep_*` variable
/// at all, so this only holds because the message bag is diffed by count.
#[test]
fn every_action_in_every_path_is_recoverable() {
    let g = load();
    for path in &g.paths {
        let mut prev = &path.start;
        for step in &path.steps {
            let before = g.state(prev).unwrap();
            let after = g.state(&step.to).unwrap();
            recover(&step.action, before, after)
                .unwrap_or_else(|e| panic!("path {} step {}: {e}", path.index, step.action));
            prev = &step.to;
        }
    }
}

/// The state transfer sub-protocol is actually exercised — the whole point
/// of targeting this spec. If a future model stops reaching it, that is a
/// coverage regression worth failing on rather than passing quietly.
#[test]
fn the_suite_reaches_the_state_transfer_sub_protocol() {
    let g = load();
    let covered = g.action_coverage();
    for action in ["SendGetState", "ReceiveGetState", "ReceiveNewState"] {
        assert!(
            covered.contains_key(action),
            "{action} is absent; the model no longer produces a replica that \
             falls behind and recovers"
        );
    }
}

/// Every action in the recovery table is exercised — there is no
/// `ResendSVC` in this spec to leave uncovered, so unlike the view-change
/// fixture this one has no gap at all. Asserted so that a future model
/// that quietly stops covering something is noticed.
#[test]
fn no_action_is_left_uncovered() {
    let g = load();
    let covered = g.action_coverage();
    let mut missing: Vec<&str> = known_actions()
        .keys()
        .copied()
        .filter(|a| !covered.contains_key(a))
        .collect();
    missing.sort_unstable();
    assert!(missing.is_empty(), "coverage gap: {missing:?}");
}

/// The abstraction function must reproduce `Init` exactly.
#[test]
fn a_fresh_cluster_matches_the_specs_initial_state() {
    let g = load();
    let init = g.state(&g.paths[0].start).unwrap();
    let actual = abstract_state(&World::new(REPLICA_COUNT));
    for var in COMPARED_VARS {
        assert_eq!(actual.get(var), init.get(var), "{var} differs at Init");
    }
}

/// The main event. Includes the `AnyDest` reconciliation: the spec sends
/// one unaddressed `GetState`, the port broadcasts to every peer, and the
/// driver folds those copies into the spec's single bag entry — if that
/// fold were wrong, `messages` would diverge the moment state transfer
/// starts.
#[test]
fn every_generated_path_replays_without_divergence() {
    let g = load();
    let mut failures = Vec::new();
    for path in &g.paths {
        if let Outcome::Failed(f) = run_path(&g, path, REPLICA_COUNT) {
            failures.push(f);
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} paths diverged; first:\n{}",
        failures.len(),
        g.paths.len(),
        failures[0]
    );
}

/// Paths that reach `ReceiveNewState` are complete transfers; the rest are
/// traversal prefixes. Both must replay.
#[test]
fn complete_transfers_replay() {
    let g = load();
    let complete: Vec<_> = g.complete_paths(END_ACTION).collect();
    assert_eq!(
        complete.len(),
        16,
        "no path completes a state transfer, so the END_ACTION was never reached"
    );
    for path in complete {
        assert!(
            matches!(run_path(&g, path, REPLICA_COUNT), Outcome::Passed { .. }),
            "complete path {} diverged",
            path.index
        );
    }
}
