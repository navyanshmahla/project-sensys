//! Internal compiler middle-end.
//!
//! The logical plan is intentionally not part of SenSys's stable serialized
//! artifact. `core_ir::plan` builds it from core IR: a deterministic dataflow
//! DAG for the optimizer and physical planner.

pub(crate) mod ir;

#[cfg(test)]
mod tests;
