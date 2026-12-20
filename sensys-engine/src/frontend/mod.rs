pub mod ast;
mod core;
mod lower;
mod lower_core;
pub(crate) mod query;
mod parser;
mod semantic;

pub use lower::*;
pub use parser::*;
pub use semantic::*;
#[allow(unused_imports)]
pub(crate) use self::core::{compile_sensys_core, compile_sensys_core_diagnostics};

use crate::diagnostic::{Diagnostic, ParseError};
use crate::policy_ir::CompiledPolicyProgramIr;
use std::fmt;

#[derive(Debug)]
pub enum CompileError {
    Parse(ParseError),
    Semantic(SemanticError),
    Lower(LowerError),
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(e) => write!(f, "{e}"),
            Self::Semantic(e) => write!(f, "{e}"),
            Self::Lower(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for CompileError {}
impl From<ParseError> for CompileError {
    fn from(v: ParseError) -> Self {
        Self::Parse(v)
    }
}
impl From<SemanticError> for CompileError {
    fn from(v: SemanticError) -> Self {
        Self::Semantic(v)
    }
}
impl From<LowerError> for CompileError {
    fn from(v: LowerError) -> Self {
        Self::Lower(v)
    }
}

/// Compiles a source, reporting every error found: all parse errors (with
/// recovery between declarations), or else the first error of each policy.
pub fn compile_sensys_diagnostics(
    source: &str,
    ctx: LoweringContext,
) -> Result<CompiledPolicyProgramIr, Vec<Diagnostic>> {
    let ast = parse_sensys_all(source).map_err(|e| e.into_iter().map(Diagnostic::from).collect::<Vec<_>>())?;
    let validated =
        validate_sensys_all(ast).map_err(|e| e.into_iter().map(Diagnostic::from).collect::<Vec<_>>())?;
    lower_sensys(validated, ctx).map_err(|e| vec![Diagnostic::from(e)])
}

impl CompileError {
    /// The error as a renderable diagnostic.
    pub fn diagnostic(&self) -> Diagnostic {
        match self {
            Self::Parse(e) => e.clone().into(),
            Self::Semantic(e) => e.clone().into(),
            Self::Lower(e) => e.clone().into(),
        }
    }
}

pub fn compile_sensys_source(
    source: &str,
    ctx: LoweringContext,
) -> Result<CompiledPolicyProgramIr, CompileError> {
    #[cfg(test)]
    self::core::tests::cross_check(source, &ctx);
    let ast = parse_sensys(source)?;
    let validated = validate_sensys(ast)?;
    Ok(lower_sensys(validated, ctx)?)
}
