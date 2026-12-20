//! The incremental backend, on DBSP (the `dbsp` cargo feature).
//!
//! DBSP maintains what depends only on a session's history as events are
//! appended. A decision then looks its rows up by key and finishes with the
//! reference evaluator, so it must always agree with
//! `runtime::reference`.
//!
//! `data` is the bridge between our exact values and DBSP's row types.

pub(crate) mod data;

#[cfg(test)]
mod tests;
