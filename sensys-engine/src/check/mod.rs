//! Compile-time warnings for simple contradictions (`sensys check`, and the
//! warnings `sensys compile` prints).
//!
//! The checker reads only the proposed event's fields, the environment and
//! literals; it never models history. Anything it does not understand
//! (lets, quantifiers, arithmetic, path-to-path comparisons, `any` fields,
//! functions and other extensions)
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

use crate::core_ir::ext::Registry;
use crate::core_ir::ir::CoreProgram;
use crate::frontend::{compile_sensys_core, LoweringContext};

/// Compiles a `.sensys` source and checks its policies.
pub fn check_sensys_source(source: &str, context: LoweringContext) -> Result<CheckReport, String> {
    let program = compile_sensys_core(source, context).map_err(|e| e.to_string())?;
    Ok(check_core(&program, &Registry::builtin()))
}

/// Checks a program compiled from `source`; findings carry source excerpts.
/// A bridge until the CLI reads core IR: compiles `source` again, to core IR.
pub fn check_compiled(program: &crate::policy_ir::CompiledPolicyProgramIr, source: &str) -> CheckReport {
    let context = LoweringContext {
        policy_bundle_id: program.bundle.policy_bundle_id.clone(),
        version: program.bundle.version.clone(),
        environment_id: program.bundle.environment_id.clone(),
    };
    match compile_sensys_core(source, context) {
        Ok(core) => check_core(&core, &Registry::builtin()),
        Err(_) => CheckReport { format: CHECK_FORMAT, findings: Vec::new() },
    }
}

/// Checks a core IR program. Findings carry source excerpts when the
/// program has origins.
pub(crate) fn check_core(program: &CoreProgram, registry: &Registry) -> CheckReport {
    questions::check_program(program, registry)
}

#[cfg(test)]
mod tests;
