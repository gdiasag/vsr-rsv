//! Replays Mocket-generated test cases against the `vsr-view-change`
//! implementation.
//!
//! See `STRATEGY.md` at the crate root for the pipeline, the measurements
//! behind it, and what this catches that Mocket's Java testbed does not.

pub mod action;
pub mod driver;
pub mod graph;
pub mod tla;
