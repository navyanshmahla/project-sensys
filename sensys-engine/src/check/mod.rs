//! Policy reconciliation (`sensys check`): a symbolic twin of the reference
//! evaluator over Z3. For each tool it asks whether the final decision can be
//! ALLOW and whether each policy can apply, fail, or change the decision. A
//! "no" is a proof over every history and environment.
mod bindings;
mod expr;
mod policy;
mod questions;
mod report;
mod symbols;
pub(crate) mod val;

pub use report::{Answer, CheckReport, Example, Finding, FindingKind, Question, QuestionResult, CHECK_FORMAT};

use crate::frontend::{compile_sensys_source, LoweringContext};
use crate::policy_ir::CompiledPolicyProgramIr;

#[derive(Debug, Clone)]
pub struct CheckOptions {
    /// Solver timeout per question, in milliseconds.
    pub timeout_ms: u32,
    /// History rows per (tool, status) stream when searching for examples.
    pub max_rows: usize,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self { timeout_ms: 10_000, max_rows: 4 }
    }
}

/// Compiles a `.sensys` source and checks its policies.
pub fn check_sensys_source(
    source: &str,
    context: LoweringContext,
    options: &CheckOptions,
) -> Result<CheckReport, String> {
    let program = compile_sensys_source(source, context).map_err(|e| e.to_string())?;
    Ok(check_policy_ir(&program, options))
}

/// Checks a compiled PolicyIR program.
pub fn check_policy_ir(program: &CompiledPolicyProgramIr, options: &CheckOptions) -> CheckReport {
    questions::check_program(program, options)
}

#[cfg(test)]
mod tests;
