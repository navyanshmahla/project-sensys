//! Compile-time warnings for simple contradictions (`sensys check`, and the
//! warnings `sensys compile` prints).
//!
//! The checker reads only the proposed event's fields, the environment and
//! literals; it never models history. Anything it does not understand
//! (bindings, quantifiers, arithmetic, path-to-path comparisons, `any` fields)
//! is opaque: it may be TRUE, FALSE, MISSING or ERROR. Every warning is a
//! claim that something is impossible, and opaque parts only make more things
//! possible, so they can hide a warning but never cause a wrong one. Answers
//! are deterministic: formulas have a fixed size cap instead of a timeout.
//!
//! Warnings never change runtime decisions.
mod atoms;
mod domain;
mod formula;
mod lint;
mod questions;
mod report;
mod source;

pub use report::{CheckReport, Finding, FindingKind, SourceRef, CHECK_FORMAT};

use crate::frontend::{compile_sensys_source, LoweringContext};
use crate::policy_ir::CompiledPolicyProgramIr;

/// Compiles a `.sensys` source and checks its policies.
pub fn check_sensys_source(source: &str, context: LoweringContext) -> Result<CheckReport, String> {
    let program = compile_sensys_source(source, context).map_err(|e| e.to_string())?;
    Ok(check_compiled(&program, source))
}

/// Checks a program compiled from `source`; findings carry source excerpts.
pub fn check_compiled(program: &CompiledPolicyProgramIr, source: &str) -> CheckReport {
    questions::check_program(program, source::Sources::parse(source).as_ref())
}

/// Checks a compiled PolicyIR program; findings carry no source excerpts.
pub fn check_policy_ir(program: &CompiledPolicyProgramIr) -> CheckReport {
    questions::check_program(program, None)
}

#[cfg(test)]
mod tests;
