//! Expression evaluation.

use super::{Executor, Frame};
use crate::core_ir::error;
use crate::core_ir::ir::{CoreExpr, PathRoot};
use crate::core_ir::value::{binary, literal, unary};
use crate::core_ir::value::{EvalResult, Value};
use crate::core_ir::ir::{BinaryOpIr, CollectionQuantifierIr, UnaryOpIr};
use std::collections::BTreeMap;

impl Executor<'_> {
    pub(super) fn eval(&mut self, expr: &CoreExpr, frame: &Frame) -> EvalResult<Value> {
        self.expr(expr, frame, &BTreeMap::new())
    }

    fn expr(
        &mut self,
        expr: &CoreExpr,
        frame: &Frame,
        vars: &BTreeMap<String, Value>,
    ) -> EvalResult<Value> {
        match expr {
            // `let EXISTS` / `let NOT EXISTS` ask only whether rows survive.
            CoreExpr::Unary {
                op: op @ (UnaryOpIr::Exists | UnaryOpIr::NotExists),
                expr: inner,
            } if matches!(inner.as_ref(), CoreExpr::Path { root: PathRoot::Let(_), segments } if segments.is_empty()) =>
            {
                let CoreExpr::Path {
                    root: PathRoot::Let(name),
                    ..
                } = inner.as_ref()
                else {
                    unreachable!("guarded by the match arm");
                };
                let exists = self.let_exists(name)?;
                Ok(Value::Boolean(exists == (*op == UnaryOpIr::Exists)))
            }
            CoreExpr::Literal { value } => literal(value),
            CoreExpr::Path { root, segments } => {
                let value = match root {
                    PathRoot::Event => self.input.event.value.clone(),
                    PathRoot::Environment => self.input.environment.clone(),
                    PathRoot::Alias(name) => frame
                        .aliases
                        .get(name)
                        .cloned()
                        .ok_or_else(|| error("unknown alias"))?,
                    PathRoot::Let(name) => self.let_value(name)?,
                    PathRoot::Variable(name) => vars
                        .get(name)
                        .cloned()
                        .ok_or_else(|| error("unknown variable"))?,
                };
                let value = value.path(segments)?;
                if value == Value::Missing {
                    // Kept for the reason: the last value found missing
                    // is the one a missing fault is about.
                    let name = match root {
                        PathRoot::Event => "event",
                        PathRoot::Environment => "env",
                        PathRoot::Alias(name) | PathRoot::Let(name) | PathRoot::Variable(name) => name,
                    };
                    let path: Vec<&str> = std::iter::once(name).chain(segments.iter().map(String::as_str)).collect();
                    self.missed = Some((path.join("."), matches!(root, PathRoot::Alias(_))));
                }
                Ok(value)
            }
            CoreExpr::GroupKey { slot } => frame
                .groups
                .get(slot)
                .cloned()
                .ok_or_else(|| error("unknown group slot")),
            CoreExpr::AggregateValue { slot } => frame
                .aggregates
                .get(slot)
                .cloned()
                .ok_or_else(|| error("unknown aggregate slot")),
            CoreExpr::Array { items } => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    values.push(self.expr(item, frame, vars)?);
                }
                Ok(Value::Array(values))
            }
            CoreExpr::Record { fields } => {
                let mut values = BTreeMap::new();
                for field in fields {
                    values.insert(field.name.clone(), self.expr(&field.value, frame, vars)?);
                }
                Ok(Value::Record(values))
            }
            CoreExpr::Unary { op, expr } => unary(*op, self.expr(expr, frame, vars)?),
            CoreExpr::Binary { op, left, right } => {
                let left = self.expr(left, frame, vars)?;
                left.required()?;
                match op {
                    BinaryOpIr::And if !left.boolean()? => return Ok(Value::Boolean(false)),
                    BinaryOpIr::Or if left.boolean()? => return Ok(Value::Boolean(true)),
                    _ => {}
                }
                let right = self.expr(right, frame, vars)?;
                binary(*op, left, right)
            }
            CoreExpr::Quantifier {
                quantifier,
                variable,
                collection,
                predicate,
            } => {
                let items = self.expr(collection, frame, vars)?.array()?;
                let mut locals = vars.clone();
                for item in items {
                    locals.insert(variable.clone(), item);
                    let pass = self.expr(predicate, frame, &locals)?.boolean()?;
                    match (quantifier, pass) {
                        (CollectionQuantifierIr::All, false)
                        | (CollectionQuantifierIr::None, true) => return Ok(Value::Boolean(false)),
                        (CollectionQuantifierIr::Any, true) => return Ok(Value::Boolean(true)),
                        _ => {}
                    }
                }
                Ok(Value::Boolean(*quantifier != CollectionQuantifierIr::Any))
            }
            CoreExpr::Call { function, args } => {
                let mut values = Vec::with_capacity(args.len());
                for arg in args {
                    values.push(self.expr(arg, frame, vars)?);
                }
                let registry = self.registry;
                match registry.function(function) {
                    Some(f) => f.eval(values),
                    None => Err(error("unknown function")),
                }
            }
        }
    }
}
