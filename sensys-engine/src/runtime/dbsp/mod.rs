//! The incremental backend, on DBSP (the `dbsp` cargo feature).
//!
//! DBSP maintains what depends only on a session's history as events are
//! appended. A decision then looks its rows up by key and finishes with the
//! reference evaluator, so it must always agree with
//! `runtime::reference`.
//!
//! - `data`: our exact values as DBSP row types.
//! - `compile`: what to keep for a program, and what a decision may skip.
//! - `backend`: the circuit, its views and the `Backend` implementation.
//! - `storage`: checkpoints on disk.

#[cfg(feature = "dbsp")]
pub(crate) mod backend;
// Needs nothing from DBSP, and `sensys explain-plan` reports it in any build.
pub(crate) mod compile;
#[cfg(feature = "dbsp")]
pub(crate) mod data;
#[cfg(feature = "dbsp")]
mod storage;

#[cfg(all(test, feature = "dbsp"))]
mod tests;
