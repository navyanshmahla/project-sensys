//! Mael Engine.
//!
//! This crate currently defines the V1 IR, developer-facing `.mael` syntax
//! primitives, span-aware AST nodes, and AST-to-IR lowering. Parser, semantic
//! validation, and runtime enforcement are intentionally out of scope for now.

pub mod artifact;
pub mod ast;
pub mod diagnostic;
pub mod error;
pub mod ir;
pub mod lexer;
pub mod lower;
pub mod parser;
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
pub use syntax::*;
pub use value::*;
