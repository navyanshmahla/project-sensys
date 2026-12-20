//! Compile-time warnings for simple contradictions (`sensys check`, and the
//! warnings `sensys compile` prints).
//!
//! The checker reads only the proposed event's fields, the environment and
//! literals; it never models history. Anything it does not understand
//! (lets, quantifiers, arithmetic, path-to-path comparisons, `any` fields,
//! functions and other extensions)
//! is opaque: it may be TRUE, FALSE, MISSING or ERROR. Every warning is a
//! claim that something is impossible, and opaque parts only make more things
//! possible, so they can hide a warning but never cause a wrong one. Answers
//! are deterministic: formulas have a fixed size cap instead of a timeout.
//!
//! Warnings never change runtime decisions.
mod atoms;
mod domain;
mod formula;
mod lint;
mod questions;
mod report;
mod source;

pub use report::{CheckReport, Finding, FindingKind, SourceRef, CHECK_FORMAT};

use crate::core_ir::ext::Registry;
use crate::core_ir::ir::{CoreExpr, CoreProgram, ExactNumberIr, LiteralIr, PathRoot, RecordField};
use crate::optimizer::reference::Value;
use crate::frontend::{compile_sensys_core, LoweringContext};

/// Compiles a `.sensys` source and checks its policies.
pub fn check_sensys_source(source: &str, context: LoweringContext) -> Result<CheckReport, String> {
    let program = compile_sensys_core(source, context).map_err(|e| e.to_string())?;
    Ok(check_core(&program, &Registry::builtin()))
}

/// Checks a core IR program. Findings carry source excerpts when the
/// program has origins.
pub(crate) fn check_core(program: &CoreProgram, registry: &Registry) -> CheckReport {
    questions::check_program(program, registry)
}

/// Checks a program as one deployment runs it: every `env` path in a trigger
/// or check that the loaded `environment` gives a constant value is replaced
/// by that value. Finds what only these values make impossible, such as
/// `REQUIRE amount < env.limit` when the deployment sets `limit` to 0.
pub(crate) fn check_deployed(
    program: &CoreProgram,
    registry: &Registry,
    environment: &Value,
) -> CheckReport {
    let mut program = program.clone();
    for rule in &mut program.rules {
        for expr in rule.trigger.filters.iter_mut().chain(&mut rule.check) {
            substitute(expr, environment);
        }
    }
    check_core(&program, registry)
}

fn substitute(expr: &mut CoreExpr, environment: &Value) {
    if let CoreExpr::Path { root: PathRoot::Environment, segments } = expr {
        let value = segments.iter().try_fold(environment, |value, name| match value {
            Value::Record(fields) => fields.get(name),
            _ => None,
        });
        if let Some(constant) = value.and_then(constant) {
            *expr = constant;
        }
        return;
    }
    match expr {
        CoreExpr::Literal { .. }
        | CoreExpr::Path { .. }
        | CoreExpr::GroupKey { .. }
        | CoreExpr::AggregateValue { .. } => {}
        CoreExpr::Array { items } | CoreExpr::Call { args: items, .. } => {
            items.iter_mut().for_each(|e| substitute(e, environment))
        }
        CoreExpr::Record { fields } => {
            fields.iter_mut().for_each(|f| substitute(&mut f.value, environment))
        }
        CoreExpr::Unary { expr, .. } => substitute(expr, environment),
        CoreExpr::Binary { left, right, .. } => {
            substitute(left, environment);
            substitute(right, environment);
        }
        CoreExpr::Quantifier { collection, predicate, .. } => {
            substitute(collection, environment);
            substitute(predicate, environment);
        }
    }
}

/// A value as a constant expression; `None` when it has no literal form
/// (timestamps, MISSING).
fn constant(value: &Value) -> Option<CoreExpr> {
    let literal = |value| Some(CoreExpr::Literal { value });
    match value {
        Value::Missing | Value::Timestamp(_) => None,
        Value::Null => literal(LiteralIr::Null),
        Value::Boolean(b) => literal(LiteralIr::Boolean(*b)),
        Value::String(s) => literal(LiteralIr::String(s.clone())),
        Value::Number(n) => literal(LiteralIr::Number(ExactNumberIr {
            numerator: n.numerator().to_string(),
            denominator: n.denominator().to_string(),
        })),
        Value::Duration(d) => literal(LiteralIr::Duration { nanoseconds: d.to_string() }),
        Value::Array(items) => Some(CoreExpr::Array {
            items: items.iter().map(constant).collect::<Option<_>>()?,
        }),
        Value::Record(fields) => Some(CoreExpr::Record {
            fields: fields
                .iter()
                .map(|(name, v)| Some(RecordField { name: name.clone(), value: constant(v)? }))
                .collect::<Option<_>>()?,
        }),
    }
}

#[cfg(test)]
mod tests;
