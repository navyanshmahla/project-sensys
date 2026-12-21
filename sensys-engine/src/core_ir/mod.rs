//! Core IR: a small, stable program representation that front ends (the
//! Python SDK, `.sensys`) compile to and every backend reads.
//!
//! Two layers:
//! - a fixed core that changes rarely: expressions (`ir::expr`), query
//!   operators over the event log (`ir::query`), and rules (`ir::program`);
//! - extension points resolved by name against `ext::Registry`: output
//!   kinds, aggregates and functions. Event kinds are plain data.
//!
//! A new feature such as a reward output is one file in `ext/` and one line
//! in `Registry::builtin`; the IR, `validate` and `eval` do not change.
//!
//! `eval` is the reference semantics. `plan` (test-only) builds the logical
//! plan that the second evaluator in `crate::oracle` walks.

pub(crate) mod draft;
pub(crate) mod eval;
pub(crate) mod explain;
pub(crate) mod ext;
pub(crate) mod infer;
pub(crate) mod io;
pub(crate) mod ir;
#[cfg(test)]
pub(crate) mod plan;
pub(crate) mod judgments;
pub(crate) mod messages;
pub(crate) mod tools;
pub(crate) mod validate;
pub(crate) mod value;

#[cfg(test)]
pub(crate) mod tests;

#[allow(unused_imports)]
pub(crate) use eval::{decide, evaluate, evaluate_let, CoreEvaluation, CoreEvent, CoreInput};
#[allow(unused_imports)]
pub(crate) use ext::Registry;
#[allow(unused_imports)]
pub(crate) use ir::CoreProgram;
#[allow(unused_imports)]
pub(crate) use validate::validate;

use value::Fault;

pub(crate) fn error(message: &str) -> Fault {
    Fault::Error(message.into())
}
