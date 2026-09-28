//! Mael Engine.
//!
//! This crate currently defines the V1 IR, developer-facing `.mael` syntax
//! primitives, span-aware AST nodes, semantic validation, and AST-to-IR
//! lowering plus runtime enforcement kernels.

pub mod artifact;
pub mod ast;
pub mod diagnostic;
pub mod error;
pub mod ir;
pub mod lexer;
pub mod lower;
pub mod parser;
pub mod runtime;
pub mod semantic;
pub mod syntax;
pub mod value;

pub use artifact::*;
pub use ast::*;
pub use diagnostic::*;
pub use error::MaelTypeError;
pub use ir::*;
pub use lexer::*;
pub use lower::*;
pub use parser::*;
pub use runtime::*;
pub use semantic::*;
pub use syntax::*;
pub use value::*;
