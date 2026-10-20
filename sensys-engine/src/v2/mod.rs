pub mod ast;
mod lower;
mod parser;
mod semantic;

pub use lower::*;
pub use parser::*;
pub use semantic::*;

use crate::diagnostic::ParseError;
use crate::lower::LoweringContext;
use crate::policy_ir::CompiledPolicyProgramIr;
use std::fmt;

#[derive(Debug)]
pub enum CompileErrorV2 {
    Parse(ParseError),
    Semantic(SemanticErrorV2),
    Lower(LowerErrorV2),
}

impl fmt::Display for CompileErrorV2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(e) => write!(f, "{e}"),
            Self::Semantic(e) => write!(f, "{e}"),
            Self::Lower(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for CompileErrorV2 {}
impl From<ParseError> for CompileErrorV2 {
    fn from(v: ParseError) -> Self {
        Self::Parse(v)
    }
}
impl From<SemanticErrorV2> for CompileErrorV2 {
    fn from(v: SemanticErrorV2) -> Self {
        Self::Semantic(v)
    }
}
impl From<LowerErrorV2> for CompileErrorV2 {
    fn from(v: LowerErrorV2) -> Self {
        Self::Lower(v)
    }
}

pub fn compile_sensys_v2_source(
    source: &str,
    ctx: LoweringContext,
) -> Result<CompiledPolicyProgramIr, CompileErrorV2> {
    let ast = parse_sensys_v2(source)?;
    let validated = validate_sensys_v2(ast)?;
    Ok(lower_sensys_v2(validated, ctx)?)
}
