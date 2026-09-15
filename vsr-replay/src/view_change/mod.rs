//! Replay target for `VR_INC_RESEND.tla`, against the `vsr-view-change`
//! crate.
//!
//! [`action`] recovers each action's parameters from the state diff;
//! [`driver`] executes them and compares the full state. Both are specific
//! to this spec — see [`crate::state_transfer`] for the sibling target and
//! the crate doc for why *these* two modules are separate while
//! [`crate::tla`] and [`crate::graph`] are shared.

pub mod action;
pub mod driver;
