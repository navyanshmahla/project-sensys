//! Mael Engine.
//!
//! This crate currently defines the V1 IR, developer-facing `.mael` syntax
//! primitives, span-aware AST nodes, and AST-to-IR lowering. Parser, semantic
//! validation, and runtime enforcement are intentionally out of scope for now.

pub mod ast;
pub mod error;
pub mod ir;
pub mod lower;
pub mod syntax;
pub mod value;

pub use ast::*;
pub use error::MaelTypeError;
pub use ir::*;
pub use lower::*;
pub use syntax::*;
pub use value::*;
