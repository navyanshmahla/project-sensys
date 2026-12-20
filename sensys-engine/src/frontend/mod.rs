pub mod ast;
mod core;
mod lower_core;
mod parser;
pub(crate) mod query;
mod semantic;

pub(crate) use self::core::{compile_sensys_core, compile_sensys_core_diagnostics};
pub use lower_core::{LowerError, LoweringContext};
pub use parser::*;
pub use semantic::*;

use crate::diagnostic::{Diagnostic, ParseError};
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
