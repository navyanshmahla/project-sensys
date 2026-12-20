//! The logical plan: an older, internal form of a program as a dataflow DAG.
//!
//! Nothing runs it any more. `ir` still holds a few catalog and enum types
//! the front end and core IR use, and in tests `core_ir::plan` builds
//! logical plans for the second evaluator (`crate::oracle`).

pub(crate) mod ir;

#[cfg(test)]
mod tests;
