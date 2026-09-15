//! End-to-end replay of Mocket-generated test cases against
//! `vsr-view-change`.
//!
//! The fixture is a 90-path subset, cut by `scripts/make-fixture.py`, of a
//! real run of the pipeline: `tlc -dump dot,colorize,actionlabels` on
//! `VR_INC_RESEND.tla` at `ReplicaCount=3, Values={v1}`, then
//! `path_generator.py ReceiveSV`. That model is 52,635 states and yields
//! 42,324 paths / 509,744 steps in full; the subset keeps every action the
//! full suite covers, including normal operations, so the oracle here
//! compares real log contents rather than the empty logs of the
//! view-changes-only model.
//!
//! `scripts/generate.sh` regenerates the full suite. See `STRATEGY.md` for
//! the measured table of what each bound buys.

use std::path::{Path, PathBuf};

use vsr_replay::graph::Graph;
use vsr_replay::view_change::action::{known_actions, recover};
use vsr_replay::view_change::driver::{abstract_state, run_path, Outcome, World, COMPARED_VARS};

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
    assert_eq!(g.paths.len(), 90);
    assert_eq!(g.states.len(), 178);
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
    assert_eq!(recovered, 560);
}

/// The suite exercises every action in the recovery table except
/// `ResendSVC` — a gap in the *model*, not in the table. `RequiresResend`
/// needs a peer that consumes r's `StartViewChange` without answering at
/// r's view, which under increment mode means a peer two or more views
/// behind. `StartViewOnTimerLimit = 1` caps the view spread at one, so the
/// guard is unsatisfiable and TLC never generates the edge; `SVOTL = 2`
/// should reach it. Asserted so that the day a model does cover it, this
/// test says so.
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
        vec!["ResendSVC"],
        "ResendSVC needs a view spread of at least two, i.e. StartViewOnTimerLimit >= 2"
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
    assert_eq!(steps, 560);
}

/// A path that reaches the `END_ACTION` is a complete scenario; one that
/// stops earlier is a traversal prefix, because `path_generator.py` also
/// terminates a path when every out-edge is already covered. Both must
/// replay, so nothing here may treat a short path as a failure.
#[test]
fn complete_scenarios_and_traversal_prefixes_both_replay() {
    let g = load();
    let complete = g.complete_paths(END_ACTION).count();
    assert_eq!(complete, 16);
    assert!(complete < g.paths.len(), "the fixture holds prefixes too");
    for path in g.complete_paths(END_ACTION) {
        assert!(
            matches!(run_path(&g, path, REPLICA_COUNT), Outcome::Passed { .. }),
            "complete path {} diverged",
            path.index
        );
    }
}
