//! Mael Engine.
//!
//! This crate currently defines the V1 IR and developer-facing `.mael` syntax
//! primitives. Parser, AST, semantic validation, lowering, and runtime
//! enforcement are intentionally out of scope for this first pass.

pub mod error;
pub mod ir;
pub mod syntax;
pub mod value;

pub use error::MaelTypeError;
pub use ir::*;
pub use syntax::*;
pub use value::*;

