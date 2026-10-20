//! Internal V2 compiler middle-end.
//!
//! The logical plan is intentionally not part of SenSys's stable serialized
//! artifact. It normalizes PolicyIR into a deterministic relational/dataflow
//! DAG for the optimizer and physical planner.

pub(crate) mod ir;
pub(crate) mod planner;

#[cfg(test)]
mod tests;
