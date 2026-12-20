//! SenSys Engine.
//!
//! `.sensys` compiles to core IR (`Compiled`), the canonical program. The
//! planner, optimizer and physical plans are internal and rebuilt from it.

pub mod api;
pub mod artifact;
pub mod check;
mod compiled;
#[allow(dead_code)]
pub(crate) mod core_ir;
pub mod diagnostic;
#[allow(dead_code)]
pub(crate) mod incremental_algebra;
#[allow(dead_code)]
pub(crate) mod incremental_plan;
pub mod lexer;
#[allow(dead_code)]
pub(crate) mod logical_plan;
#[allow(dead_code)]
pub(crate) mod optimizer;
#[allow(dead_code)]
pub(crate) mod physical_plan;
pub mod runtime;
pub mod span;
pub mod frontend;

pub use artifact::*;
pub use compiled::{Compiled, PlanStage, CORE_FORMAT};
pub use diagnostic::*;
pub use incremental_plan::debug::compile_incremental_plan_debug_json;
pub use lexer::*;
pub use physical_plan::debug::compile_physical_plan_debug_json;
pub use runtime::{Runtime, TraceReport};
pub use span::*;
pub use frontend::*;
