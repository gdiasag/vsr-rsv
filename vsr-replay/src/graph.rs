//! Loads the `.node` / `.edge` pair that Mocket's `path_generator.py`
//! writes out of TLC's state graph.
//!
//! # The formats
//!
//! `path_generator.py` emits exactly two files, and both are trivially
//! shaped — all the difficulty is in what they *omit* (see
//! [`crate::view_change::action`] and [`crate::state_transfer::action`]).
//!
//! **`.node`** — one line per state in the graph:
//!
//! ```text
//! <fingerprint> <dot label>
//! ```
//!
//! The fingerprint is TLC's 64-bit state fingerprint, printed signed, so it
//! may start with `-`. The label is the state's variable assignments with
//! `\n` and `\\` as literal two-character escapes; [`crate::tla::parse_state`]
//! handles it.
//!
//! **`.edge`** — one line per generated test case:
//!
//! ```text
//! s0 Action1 s1 Action2 s2 ... ActionN sN
//! ```
//!
//! Alternating state id and action name, starting and ending on a state.
//! Every path starts at the graph's root, i.e. the initial state.
//!
//! # Two properties of the generated paths worth knowing
//!
//! The traversal in `path_generator.py` is **edge-coverage guided**, not
//! path-coverage: it forks a new path whenever a node has more than one
//! unvisited out-edge, and stops a path when it reaches the `END_ACTION`
//! *or* when every out-edge from the current state has already been
//! visited by some earlier path. Measured on `VR_INC_RESEND.tla` bounded to
//! the pure view-change sub-protocol (1,582 states, 6,211 edges), that
//! yields 2,743 paths of which **only 470 — 17% — actually reach the
//! `END_ACTION`**. The rest are prefixes that stop mid-protocol. A replay
//! run must not treat a short path as a failure.
//!
//! Second, TLC writes a `strict digraph`, so parallel edges between the
//! same pair of states collapse and only one action label survives. On the
//! model above no `(source, target)` pair carries two different labels, so
//! nothing was lost there — but that is a property of the model, not a
//! guarantee, and [`Graph::load`] is where you would notice if it stopped
//! holding.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use crate::tla::{parse_state, ParseError, TlaState};

/// TLC's state fingerprint, as printed. Kept as the exact string from the
/// file rather than parsed to `i64`: it is only ever used as a key and for
/// error messages, and round-tripping it risks a mismatch on `-0` or on a
/// value outside `i64`.
pub type StateId = String;

/// One step of a generated test case: an action name, and the state TLC
/// says the spec is in after it.
///
/// The action name is all TLC's dot dump carries — no parameters. See
/// the per-spec `action` modules for how the rest is recovered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub action: String,
    pub to: StateId,
}

/// One generated test case: an initial state and a sequence of steps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestPath {
    /// Index of this path in the `.edge` file, for reporting.
    pub index: usize,
    pub start: StateId,
    pub steps: Vec<Step>,
}

impl TestPath {
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// The name of the action this path ends on, if any. Compare against
    /// the `END_ACTION` given to `path_generator.py` to tell a complete
    /// scenario from a traversal prefix.
    pub fn final_action(&self) -> Option<&str> {
        self.steps.last().map(|s| s.action.as_str())
    }
}

#[derive(Debug)]
pub enum LoadError {
    Io(std::io::Error),
    /// A `.node` line that did not split into an id and a label.
    MalformedNode {
        line: usize,
        text: String,
    },
    /// A `.edge` line with an even number of tokens, i.e. one that does not
    /// alternate state/action/state.
    MalformedEdge {
        line: usize,
        tokens: usize,
    },
    /// A `.edge` line referencing a state id absent from the `.node` file.
    UnknownState {
        line: usize,
        id: StateId,
    },
    Parse {
        line: usize,
        id: StateId,
        source: ParseError,
    },
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Io(e) => write!(f, "{e}"),
            LoadError::MalformedNode { line, text } => write!(
                f,
                ".node line {line} is not `<id> <label>`: {:?}",
                &text[..40.min(text.len())]
            ),
            LoadError::MalformedEdge { line, tokens } => write!(
                f,
                ".edge line {line} has {tokens} tokens; a path must alternate \
                 state/action/state and so have an odd count"
            ),
            LoadError::UnknownState { line, id } => {
                write!(
                    f,
                    ".edge line {line} references state {id}, absent from the .node file"
                )
            }
            LoadError::Parse { line, id, source } => {
                write!(f, ".node line {line} (state {id}): {source}")
            }
        }
    }
}

impl std::error::Error for LoadError {}

impl From<std::io::Error> for LoadError {
    fn from(e: std::io::Error) -> Self {
        LoadError::Io(e)
    }
}

/// A loaded `.node` / `.edge` pair.
#[derive(Debug)]
pub struct Graph {
    pub states: BTreeMap<StateId, TlaState>,
    pub paths: Vec<TestPath>,
}

impl Graph {
    pub fn load(node_path: &Path, edge_path: &Path) -> Result<Graph, LoadError> {
        let states = Self::load_nodes(node_path)?;
        let paths = Self::load_edges(edge_path, &states)?;
        Ok(Graph { states, paths })
    }

    fn load_nodes(path: &Path) -> Result<BTreeMap<StateId, TlaState>, LoadError> {
        let text = fs::read_to_string(path)?;
        let mut states = BTreeMap::new();
        for (i, line) in text.lines().enumerate() {
            let line_no = i + 1;
            if line.trim().is_empty() {
                continue;
            }
            let (id, label) = line
                .split_once(' ')
                .ok_or_else(|| LoadError::MalformedNode {
                    line: line_no,
                    text: line.to_string(),
                })?;
            let state = parse_state(label).map_err(|source| LoadError::Parse {
                line: line_no,
                id: id.to_string(),
                source,
            })?;
            states.insert(id.to_string(), state);
        }
        Ok(states)
    }

    fn load_edges(
        path: &Path,
        states: &BTreeMap<StateId, TlaState>,
    ) -> Result<Vec<TestPath>, LoadError> {
        let text = fs::read_to_string(path)?;
        let mut paths = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line_no = i + 1;
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.is_empty() {
                continue;
            }
            if tokens.len().is_multiple_of(2) {
                return Err(LoadError::MalformedEdge {
                    line: line_no,
                    tokens: tokens.len(),
                });
            }
            let check = |id: &str| -> Result<StateId, LoadError> {
                if states.contains_key(id) {
                    Ok(id.to_string())
                } else {
                    Err(LoadError::UnknownState {
                        line: line_no,
                        id: id.to_string(),
                    })
                }
            };
            let start = check(tokens[0])?;
            let mut steps = Vec::with_capacity(tokens.len() / 2);
            for pair in tokens[1..].chunks(2) {
                steps.push(Step {
                    action: pair[0].to_string(),
                    to: check(pair[1])?,
                });
            }
            paths.push(TestPath {
                index: paths.len(),
                start,
                steps,
            });
        }
        Ok(paths)
    }

    pub fn state(&self, id: &str) -> Option<&TlaState> {
        self.states.get(id)
    }

    /// How many times each action name appears across all paths. Useful for
    /// reporting which spec actions a generated suite actually covers —
    /// `ResendSVC`, for instance, never appears in a model where no message
    /// is lost, so no amount of replaying will exercise it.
    pub fn action_coverage(&self) -> BTreeMap<&str, usize> {
        let mut counts = BTreeMap::new();
        for path in &self.paths {
            for step in &path.steps {
                *counts.entry(step.action.as_str()).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Paths that end on `end_action`, i.e. the complete scenarios rather
    /// than the traversal prefixes.
    pub fn complete_paths<'a>(
        &'a self,
        end_action: &'a str,
    ) -> impl Iterator<Item = &'a TestPath> + 'a {
        self.paths
            .iter()
            .filter(move |p| p.final_action() == Some(end_action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fixture(node: &str, edge: &str) -> (tempdir::Dir, Graph) {
        let dir = tempdir::Dir::new();
        writeln_all(&dir.path().join("t.node"), node);
        writeln_all(&dir.path().join("t.edge"), edge);
        let g = Graph::load(&dir.path().join("t.node"), &dir.path().join("t.edge")).unwrap();
        (dir, g)
    }

    fn writeln_all(path: &Path, contents: &str) {
        let mut f = fs::File::create(path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
    }

    /// A minimal stand-in for the `tempfile` crate; both ports are
    /// dependency-free by design and this keeps the replay crate the same.
    mod tempdir {
        use std::path::PathBuf;
        pub struct Dir(PathBuf);
        impl Dir {
            pub fn new() -> Dir {
                let base = std::env::temp_dir().join(format!(
                    "vsr-replay-test-{}-{:?}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                std::fs::create_dir_all(&base).unwrap();
                Dir(base)
            }
            pub fn path(&self) -> &PathBuf {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    const NODES: &str = "\
1 /\\ v = <<1, 1, 1>>\\n/\\ messages = <<>>
-2 /\\ v = <<1, 2, 1>>\\n/\\ messages = <<>>
3 /\\ v = <<2, 2, 1>>\\n/\\ messages = <<>>
";

    #[test]
    fn loads_a_path_and_its_states() {
        let (_d, g) = fixture(NODES, "1 TimerSendSVC -2 ReceiveHigherSVC 3\n");
        assert_eq!(g.states.len(), 3);
        assert_eq!(g.paths.len(), 1);
        let p = &g.paths[0];
        assert_eq!(p.start, "1");
        assert_eq!(p.len(), 2);
        assert_eq!(p.steps[1].action, "ReceiveHigherSVC");
        assert_eq!(p.steps[1].to, "3");
        // Negative fingerprints are ordinary ids.
        assert!(g.state("-2").is_some());
    }

    #[test]
    fn distinguishes_complete_paths_from_traversal_prefixes() {
        let (_d, g) = fixture(
            NODES,
            "1 TimerSendSVC -2 ReceiveHigherSVC 3\n1 TimerSendSVC -2\n",
        );
        assert_eq!(g.paths.len(), 2);
        assert_eq!(g.complete_paths("ReceiveHigherSVC").count(), 1);
        assert_eq!(g.paths[1].final_action(), Some("TimerSendSVC"));
    }

    #[test]
    fn counts_action_coverage() {
        let (_d, g) = fixture(
            NODES,
            "1 TimerSendSVC -2 ReceiveHigherSVC 3\n1 TimerSendSVC -2\n",
        );
        let cov = g.action_coverage();
        assert_eq!(cov["TimerSendSVC"], 2);
        assert_eq!(cov["ReceiveHigherSVC"], 1);
        assert!(!cov.contains_key("ResendSVC"), "absent actions are absent");
    }

    #[test]
    fn rejects_an_edge_line_that_does_not_alternate() {
        let dir = tempdir::Dir::new();
        writeln_all(&dir.path().join("t.node"), NODES);
        writeln_all(&dir.path().join("t.edge"), "1 TimerSendSVC\n");
        let err = Graph::load(&dir.path().join("t.node"), &dir.path().join("t.edge")).unwrap_err();
        assert!(matches!(err, LoadError::MalformedEdge { .. }), "{err}");
    }

    #[test]
    fn rejects_a_path_referencing_an_unknown_state() {
        let dir = tempdir::Dir::new();
        writeln_all(&dir.path().join("t.node"), NODES);
        writeln_all(&dir.path().join("t.edge"), "1 TimerSendSVC 999\n");
        let err = Graph::load(&dir.path().join("t.node"), &dir.path().join("t.edge")).unwrap_err();
        assert!(matches!(err, LoadError::UnknownState { .. }), "{err}");
    }
}
