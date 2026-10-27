pub mod ast;
mod lower;
mod parser;
mod semantic;

pub use lower::*;
pub use parser::*;
pub use semantic::*;

use crate::diagnostic::ParseError;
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

pub fn compile_sensys_source(
    source: &str,
    ctx: LoweringContext,
) -> Result<CompiledPolicyProgramIr, CompileError> {
    let ast = parse_sensys(source)?;
    let validated = validate_sensys(ast)?;
    Ok(lower_sensys(validated, ctx)?)
}
