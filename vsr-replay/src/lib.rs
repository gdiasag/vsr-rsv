//! Replays Mocket-generated test cases against the two VSR ports.
//!
//! Mocket has two halves. `inputs/path_generator.py` derives `.node`/`.edge`
//! test cases from TLC's state graph and is language-agnostic; the Maven
//! module executes them against an annotated Java SUT over sockets. This
//! crate keeps the first and replaces the second.
//!
//! See `STRATEGY.md` for the pipeline, the measurements behind it, and what
//! this catches that Mocket's testbed does not.
//!
//! # Why this crate shares code when the ports do not
//!
//! `vsr-view-change` and `vsr-state-transfer` are deliberately independent
//! crates that share nothing, not even `Primary(v)` — the rule exists so
//! that no *protocol behaviour* from one spec's port can leak into the
//! other's.
//!
//! That rule does not apply here, because this crate holds no protocol
//! behaviour: it is a reader plus an oracle. [`tla`] parses TLC's value
//! grammar and [`graph`] loads the generated files, and both are
//! demonstrably spec-agnostic — the same parser reads both specs' state
//! labels without a special case. The parts that *do* encode a spec —
//! the action-recovery table and the abstraction function — are kept as
//! separate as the ports themselves, in [`view_change`] and
//! [`state_transfer`], with no code shared between them.

pub mod graph;
pub mod state_transfer;
pub mod tla;
pub mod view_change;
