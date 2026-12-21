//! The public face of a compiled program. Core IR types stay crate-private;
//! callers get the artifact bytes, warnings and plan reports.
use crate::artifact::{to_canonical_cbor, to_debug_json, ArtifactError};
use crate::check::CheckReport;
use crate::core_ir::ext::Registry;
use crate::core_ir::ir::CoreProgram;
use crate::diagnostic::Diagnostic;
use crate::frontend::{compile_sensys_core, compile_sensys_core_diagnostics, CompileError, LoweringContext};
use serde::Serialize;

/// The `format` of a compiled core IR artifact.
pub const CORE_FORMAT: &str = "sensys.core.v1";

/// A `.sensys` program compiled to core IR.
#[derive(Debug, Clone)]
pub struct Compiled(pub(crate) CoreProgram);

#[derive(Serialize)]
struct Artifact<'a> {
    format: &'static str,
    program: &'a CoreProgram,
}

impl Compiled {
    pub fn from_source(source: &str, context: LoweringContext) -> Result<Self, CompileError> {
        compile_sensys_core(source, context).map(Self)
    }

    /// Like `from_source`, reporting every error found.
    pub fn from_source_diagnostics(source: &str, context: LoweringContext) -> Result<Self, Vec<Diagnostic>> {
        compile_sensys_core_diagnostics(source, context).map(Self)
    }

    /// A program from its JSON artifact, as the Python SDK writes it
    /// (`Compiled.to_json()`), checked again. The error is JSON
    /// (`[{code, message}]`).
    pub fn from_artifact(text: &str) -> Result<Self, String> {
        crate::api::load(text).map(Self)
    }

    /// Compile-time warnings, with source excerpts.
    pub fn check(&self) -> CheckReport {
        crate::check::check_core(&self.0, &Registry::builtin())
    }

    /// The artifact as pretty JSON.
    pub fn to_json(&self) -> Result<Vec<u8>, ArtifactError> {
        to_debug_json(&self.artifact())
    }

    /// The artifact as canonical CBOR.
    pub fn to_cbor(&self) -> Result<Vec<u8>, ArtifactError> {
        to_canonical_cbor(&self.artifact())
    }

    fn artifact(&self) -> Artifact<'_> {
        Artifact { format: CORE_FORMAT, program: &self.0 }
    }

    /// The questions the program asks of a model the engine does not run,
    /// and the events each must be answered on, as JSON:
    /// `[{name, question, on: [{kind, tool?, content}]}]`.
    pub fn judgments(&self) -> String {
        serde_json::to_string(&crate::core_ir::judgments::demands(&self.0)).expect("demands serialize")
    }

    /// How the incremental backend runs each query: the rows it keeps, how
    /// a decision finds them, and what it answers from running totals.
    /// Plain text for people; the wording is not stable.
    pub fn explain_plan(&self) -> String {
        crate::runtime::dbsp::compile::explain(&self.0, &Registry::builtin())
    }
}
