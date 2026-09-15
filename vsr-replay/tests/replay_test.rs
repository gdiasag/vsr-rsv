//! End-to-end replay of Mocket-generated test cases against
//! `vsr-view-change`.
//!
//! The fixture is a 60-path subset of a real run of the pipeline —
//! `tlc -dump dot,colorize,actionlabels` on `VR_INC_RESEND.tla` bounded to
//! the pure view-change sub-protocol, then `path_generator.py ReceiveSV` —
//! chosen to cover all eight view-change actions and to include twelve
//! paths that reach the `END_ACTION`. `scripts/generate.sh` regenerates the
//! full 2,743-path suite; see `STRATEGY.md` for why the full model does not
//! fit through this pipeline at all.

use std::path::{Path, PathBuf};

use vsr_replay::action::{known_actions, recover};
use vsr_replay::driver::{abstract_state, run_path, Outcome, World, COMPARED_VARS};
use vsr_replay::graph::Graph;

const REPLICA_COUNT: u32 = 3;
const END_ACTION: &str = "ReceiveSV";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn load() -> Graph {
    let dir = fixture_dir();
    Graph::load(&dir.join("view_change.node"), &dir.join("view_change.edge"))
        .expect("fixture should load")
}

/// Every state in the fixture parses, and nothing is silently skipped.
#[test]
fn the_generated_files_parse() {
    let g = load();
    assert_eq!(g.paths.len(), 60);
    assert_eq!(g.states.len(), 106);
    assert!(g.paths.iter().all(|p| g.state(&p.start).is_some()));
}

/// Every action's parameters are recoverable from the state diff alone —
/// the property the whole pipeline rests on, since TLC's dot dump records
/// no parameters at all.
#[test]
fn every_action_in_every_path_is_recoverable() {
    let g = load();
    let mut recovered = 0;
    for path in &g.paths {
        let mut prev = &path.start;
        for step in &path.steps {
            let before = g.state(prev).unwrap();
            let after = g.state(&step.to).unwrap();
            recover(&step.action, before, after)
                .unwrap_or_else(|e| panic!("path {} step {}: {e}", path.index, step.action));
            recovered += 1;
            prev = &step.to;
        }
    }
    assert_eq!(recovered, 453);
}

/// The suite exercises every view-change action the recovery table knows
/// about, except `ResendSVC` — which is not a gap in the table but in the
/// *model*: no SVC is ever lost in this bounded run, so `ResendSVC`'s guard
/// `RequiresResend` is never satisfied and TLC never generates the edge.
/// Worth asserting, so that the day it does appear, this test notices.
#[test]
fn the_suite_covers_every_action_except_resend_svc() {
    let g = load();
    let covered = g.action_coverage();
    let mut missing: Vec<&str> = known_actions()
        .keys()
        .copied()
        .filter(|a| !covered.contains_key(a))
        .collect();
    missing.sort_unstable();
    assert_eq!(
        missing,
        vec![
            "ExecuteOp",
            "ReceiveClientRequest",
            "ReceivePrepareMsg",
            "ReceivePrepareOkMsg",
            "ResendSVC",
        ],
        "the four normal-operation actions need a model with Values non-empty; \
         ResendSVC needs a model in which a StartViewChange is lost"
    );
}

/// The abstraction function must reproduce `Init` exactly, or every later
/// comparison starts from the wrong origin.
#[test]
fn a_fresh_cluster_matches_the_specs_initial_state() {
    let g = load();
    let init = g.state(&g.paths[0].start).unwrap();
    let actual = abstract_state(&World::new(REPLICA_COUNT));
    for var in COMPARED_VARS {
        assert_eq!(actual.get(var), init.get(var), "{var} differs at Init");
    }
}

/// The main event: every generated path executes against the
/// implementation with the full state matching TLC's after every action.
#[test]
fn every_generated_path_replays_without_divergence() {
    let g = load();
    let mut steps = 0;
    let mut failures = Vec::new();
    for path in &g.paths {
        match run_path(&g, path, REPLICA_COUNT) {
            Outcome::Passed { steps: s } => steps += s,
            Outcome::Failed(f) => failures.push(f),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} paths diverged; first:\n{}",
        failures.len(),
        g.paths.len(),
        failures[0]
    );
    assert_eq!(steps, 453);
}

/// A path that reaches the `END_ACTION` is a complete scenario; one that
/// stops earlier is a traversal prefix, because `path_generator.py` also
/// terminates a path when every out-edge is already covered. Both must
/// replay, so nothing here may treat a short path as a failure.
#[test]
fn complete_scenarios_and_traversal_prefixes_both_replay() {
    let g = load();
    let complete = g.complete_paths(END_ACTION).count();
    assert_eq!(complete, 12);
    assert!(complete < g.paths.len(), "the fixture holds prefixes too");
    for path in g.complete_paths(END_ACTION) {
        assert!(
            matches!(run_path(&g, path, REPLICA_COUNT), Outcome::Passed { .. }),
            "complete path {} diverged",
            path.index
        );
    }
}
