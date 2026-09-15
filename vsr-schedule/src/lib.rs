//! The hand-written testing strategy: drive a VSR cluster through
//! adversarial delivery schedules and check what the specification
//! declares.
//!
//! This is the counterpart to `vsr-replay`, and the two differ in the one
//! way that matters for the comparison in `COMPARISON.md`.
//!
//! | | `vsr-replay` | this crate |
//! |---|---|---|
//! | schedule | the model checker's, read from a generated `.edge` file | its own, from a seed |
//! | network | the driver owns the bag and delivers where the path says | the scheduler reorders, drops and duplicates |
//! | oracle | every variable of the TLA+ state, compared to TLC's | the declared invariants, plus convergence |
//! | finds | protocol logic under the checker's schedules | environment handling, and anything needing loss |
//!
//! The consequence of the second row is the point. Replay only ever offers
//! a replica a message at a point where the path says the action fires, so
//! the guard passes and the replica is never asked to hold anything —
//! instrumented, the maximum ever held in a replica's own retention buffer
//! during a replay is **zero**. Here delivery order is the scheduler's
//! choice, so a message a replica cannot yet use goes into its own buffer,
//! which is the code path replay structurally cannot reach.
//!
//! Neither approach dominates. See `COMPARISON.md` for the measured
//! matrix.

pub mod rng;
pub mod shrink;
pub mod state_transfer;
pub mod view_change;
