//! SenSys Engine.
//!
//! This crate defines the stable V1 compiler/runtime and the versioned V2
//! relational frontend through validated PolicyIR lowering.

pub mod artifact;
pub mod ast;
pub mod diagnostic;
pub mod error;
#[allow(dead_code)]
pub(crate) mod incremental_algebra;
#[allow(dead_code)]
pub(crate) mod incremental_plan;
pub mod ir;
pub mod lexer;
#[allow(dead_code)]
pub(crate) mod logical_plan;
pub mod lower;
#[allow(dead_code)]
pub(crate) mod optimizer;
pub mod parser;
#[allow(dead_code)]
pub(crate) mod physical_plan;
pub mod policy_ir;
pub mod runtime;
pub mod semantic;
pub mod span;
pub mod syntax;
pub mod v2;
pub mod value;

pub use artifact::*;
pub use ast::*;
pub use diagnostic::*;
pub use error::SenSysTypeError;
pub use incremental_plan::debug::compile_incremental_plan_debug_json;
pub use ir::*;
pub use lexer::*;
pub use lower::*;
pub use parser::*;
pub use physical_plan::debug::compile_physical_plan_debug_json;
pub use policy_ir::{CompiledPolicyProgramIr, ExactNumberIr};
pub use runtime::*;
pub use semantic::*;
pub use span::*;
pub use syntax::*;
pub use v2::*;
pub use value::*;

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CompiledSenSysArtifact {
    V1(CompiledSenSysBundleIr),
    V2(CompiledPolicyProgramIr),
}

#[derive(Debug)]
pub enum VersionedCompileError {
    Version(ParseError),
    V1(CompileError),
    V2(CompileErrorV2),
}

impl fmt::Display for VersionedCompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Version(e) => write!(f, "{e}"),
            Self::V1(e) => write!(f, "{e}"),
            Self::V2(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for VersionedCompileError {}

pub fn compile_sensys_source_auto(
    source: &str,
    ctx: LoweringContext,
) -> Result<CompiledSenSysArtifact, VersionedCompileError> {
    match is_sensys_v2_source(source).map_err(VersionedCompileError::Version)? {
        true => compile_sensys_v2_source(source, ctx)
            .map(CompiledSenSysArtifact::V2)
            .map_err(VersionedCompileError::V2),
        false => compile_sensys_source(source, ctx)
            .map(CompiledSenSysArtifact::V1)
            .map_err(VersionedCompileError::V1),
    }
}
