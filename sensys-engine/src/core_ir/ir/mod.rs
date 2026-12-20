//! Core IR types. The fixed core: expressions, query operators, rules.
//! Extension points are names resolved against `ext::Registry`.

pub(crate) mod expr;
pub(crate) mod program;
pub(crate) mod query;
pub mod types;

pub(crate) use expr::*;
pub(crate) use program::*;
pub(crate) use query::*;
pub(crate) use types::*;
