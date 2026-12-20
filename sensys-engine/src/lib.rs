//! SenSys Engine.
//!
//! `.sensys` compiles to core IR (`Compiled`), the canonical program. A
//! `Runtime` loads it, keeps each session's history and decides tool calls;
//! what its backends build from the program is internal and rebuilt from it.

pub mod api;
pub mod artifact;
pub mod check;
mod compiled;
#[allow(dead_code)]
pub(crate) mod core_ir;
pub mod diagnostic;
pub mod lexer;
#[allow(dead_code)]
pub(crate) mod logical_plan;
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod oracle;
pub mod runtime;
pub mod span;
pub mod frontend;

pub use artifact::*;
pub use compiled::{Compiled, CORE_FORMAT};
pub use diagnostic::*;
pub use lexer::*;
pub use runtime::{Runtime, TraceReport};
pub use span::*;
pub use frontend::*;
