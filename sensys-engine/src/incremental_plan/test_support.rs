//! Test execution of compiler-generated registry bodies. Never calls the
//! logical/PolicyIR interpreters; only exact scalar primitives are shared.
use super::ir::*;
use crate::incremental_algebra::ir::{Demand, Operator};
use crate::incremental_algebra::test_support::*;
use crate::logical_plan::ir::*;
use crate::optimizer::reference::{
    value::{binary, literal, unary},
    EventStatus, Fault, Input, Outcome, Value,
};
use crate::core_ir::ir::{BinaryOpIr, CollectionQuantifierIr, DecisionIr, UnaryOpIr};
use crate::logical_plan::ir::{HistoricalStatusIr, PathRootIr, StableKeyIr};
use std::collections::{BTreeMap, BTreeSet};

fn read_binding(
    name: &str,
    demand: Demand,
    bindings: &[BindingRoot],
    read: &mut Reader<'_>,
) -> Result<Data> {
    let b = bindings
        .iter()
        .find(|b| b.name == name)
        .ok_or_else(|| error("unknown binding"))?;
    read(b.root, demand)
}

pub(crate) fn expression(
    expr: &LogicalExpr,
    layout: &RowLayout,
    row: &Row,
    ctx: &Context,
    bindings: &[BindingRoot],
    locals: &BTreeMap<String, Value>,
    read: &mut Reader<'_>,
) -> Result<Value> {
    let column = |wanted: &Column| -> Result<Value> {
        layout
            .columns
            .iter()
            .position(|c| c == wanted)
            .and_then(|i| row.values.get(i))
            .cloned()
            .ok_or_else(|| error("unknown slot"))
    };
    match expr {
        LogicalExpr::Literal { value } => literal(value),
        LogicalExpr::Path { root, segments } => {
            let value = match root {
                PathRootIr::Event => ctx.parameters["event"].clone(),
                PathRootIr::Environment => ctx.parameters["env"].clone(),
                PathRootIr::Variable(name) => locals
                    .get(name)
                    .cloned()
                    .ok_or_else(|| error("unknown variable"))?,
                PathRootIr::Binding(name) => {
                    read_binding(name, Demand::Value, bindings, read)?.value()?
                }
                PathRootIr::Alias(name) => {
                    let index = layout
                        .columns
                        .iter()
                        .position(|c| matches!(c, Column::Alias { name: n, .. } if n == name))
                        .ok_or_else(|| error("unknown alias"))?;
                    row.values[index].clone()
                }
            };
            value.path(segments)
        }
        LogicalExpr::GroupSlot { slot } => column(&Column::Group { slot: *slot }),
        LogicalExpr::AggregateSlot { slot } => column(&Column::Aggregate { slot: *slot }),
        LogicalExpr::Array { items } => items
            .iter()
            .map(|e| expression(e, layout, row, ctx, bindings, locals, read))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        LogicalExpr::Record { fields } => {
            let mut out = BTreeMap::new();
            for field in fields {
                out.insert(
                    field.name.clone(),
                    expression(&field.value, layout, row, ctx, bindings, locals, read)?,
                );
            }
            Ok(Value::Record(out))
        }
        LogicalExpr::Unary {
            op,
            expression: inner,
        } => {
            if matches!(op, UnaryOpIr::Exists | UnaryOpIr::NotExists) {
                if let LogicalExpr::Path {
                    root: PathRootIr::Binding(name),
                    segments,
                } = inner.as_ref()
                {
                    if segments.is_empty() {
                        let Data::Presence(present) =
                            read_binding(name, Demand::Presence, bindings, read)?
                        else {
                            return Err(error("expected presence"));
                        };
                        return Ok(Value::Boolean(present == (*op == UnaryOpIr::Exists)));
                    }
                }
            }
            unary(
                *op,
                expression(inner, layout, row, ctx, bindings, locals, read)?,
            )
        }
        LogicalExpr::Binary { op, left, right } => {
            let a = expression(left, layout, row, ctx, bindings, locals, read)?;
            a.required()?;
            match op {
                BinaryOpIr::And if !a.boolean()? => return Ok(Value::Boolean(false)),
                BinaryOpIr::Or if a.boolean()? => return Ok(Value::Boolean(true)),
                _ => (),
            }
            let b = expression(right, layout, row, ctx, bindings, locals, read)?;
            binary(*op, a, b)
        }
        LogicalExpr::CollectionQuantifier {
            quantifier,
            variable,
            collection,
            predicate,
        } => {
            let values =
                expression(collection, layout, row, ctx, bindings, locals, read)?.array()?;
            let mut locals = locals.clone();
            for value in values {
                locals.insert(variable.clone(), value);
                let pass =
                    expression(predicate, layout, row, ctx, bindings, &locals, read)?.boolean()?;
                if *quantifier == CollectionQuantifierIr::All && !pass {
                    return Ok(Value::Boolean(false));
                }
                if *quantifier != CollectionQuantifierIr::All && pass {
                    return Ok(Value::Boolean(*quantifier == CollectionQuantifierIr::Any));
                }
            }
            Ok(Value::Boolean(*quantifier != CollectionQuantifierIr::Any))
        }
    }
}

pub(crate) fn project_fields(value: &Value, paths: &[Vec<String>]) -> Value {
    if paths.iter().any(Vec::is_empty) {
        return value.clone();
    }
    let Value::Record(fields) = value else {
        return value.clone();
    };
    let names: BTreeSet<_> = paths.iter().filter_map(|p| p.first()).collect();
    Value::Record(
        names
            .into_iter()
            .filter_map(|name| {
                fields.get(name).map(|v| {
                    let tails = paths
                        .iter()
                        .filter(|p| p.first() == Some(name))
                        .map(|p| p[1..].to_vec())
                        .collect::<Vec<_>>();
                    (name.clone(), project_fields(v, &tails))
                })
            })
            .collect(),
    )
}

pub(crate) fn invoke(
    f: &ExpressionFunction,
    row: &Row,
    ctx: &Context,
    read: &mut Reader<'_>,
) -> Result<Vec<Value>> {
    let mut eval =
        |e: &LogicalExpr| expression(e, &f.layout, row, ctx, &f.bindings, &BTreeMap::new(), read);
    match &f.body {
        FunctionBody::Expressions(expressions) => expressions.iter().map(&mut eval).collect(),
        FunctionBody::GroupKeys(expressions) => {
            let mut out = Vec::new();
            for e in expressions {
                let value = eval(e)?;
                value.required()?;
                out.push(value);
            }
            Ok(out)
        }
        FunctionBody::SortKeys(keys) => {
            let mut out = Vec::new();
            for k in keys {
                let v = match &k.key {
                    LogicalSortKeyKind::Expression { expression } => eval(expression)?,
                    LogicalSortKeyKind::Stable { alias, key } => {
                        let (col, identity) = f
                            .layout
                            .columns
                            .iter()
                            .enumerate()
                            .find_map(|(i, c)| match c {
                                Column::Alias { name, identity, .. } if name == alias => {
                                    Some((i, *identity))
                                }
                                _ => None,
                            })
                            .ok_or_else(|| error("unknown stable alias"))?;
                        match key {
                            StableKeyIr::BindingPosition => Value::number(row.identity[identity]),
                            StableKeyIr::Step => row.values[col].clone().path(&["step".into()])?,
                            StableKeyIr::ToolCallId => {
                                row.values[col].clone().path(&["tool_call_id".into()])?
                            }
                        }
                    }
                };
                v.required()?;
                out.push(v);
            }
            Ok(out)
        }
        FunctionBody::Scope(scope) => {
            // Match SenSys's ordered all-alias evaluation, including evaluating a
            // later alias even when an earlier alias is outside the scope.
            let mut aliases = f
                .layout
                .columns
                .iter()
                .enumerate()
                .filter_map(|(i, c)| match c {
                    Column::Alias { name, .. } => Some((name, i)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            aliases.sort_by_key(|(name, _)| *name);
            let mut accept = true;
            for (_, index) in aliases {
                let value = &row.values[index];
                let step = value.clone().path(&["step".into()])?;
                let end = Value::number(ctx.step);
                let valid = match scope {
                    LogicalTemporalScope::Before { anchor } => {
                        binary(BinaryOpIr::Lt, step, eval(anchor)?)?.boolean()?
                    }
                    LogicalTemporalScope::WithinSteps { steps } => {
                        let lower = Value::number(
                            num_bigint::BigInt::from(ctx.step) - num_bigint::BigInt::from(*steps),
                        );
                        binary(BinaryOpIr::Gte, step.clone(), lower)?.boolean()?
                            && binary(BinaryOpIr::Lt, step, end)?.boolean()?
                    }
                    LogicalTemporalScope::WithinDuration { nanoseconds } => {
                        let width = nanoseconds
                            .parse::<num_bigint::BigInt>()
                            .map_err(|_| error("invalid duration"))?;
                        let ts = value
                            .clone()
                            .path(&["metadata".into(), "timestamp".into()])?;
                        binary(BinaryOpIr::Lt, step, end)?.boolean()?
                            && binary(
                                BinaryOpIr::Gte,
                                ts.clone(),
                                Value::Timestamp(&ctx.time - width),
                            )?
                            .boolean()?
                            && binary(BinaryOpIr::Lte, ts, Value::Timestamp(ctx.time.clone()))?
                                .boolean()?
                    }
                };
                accept &= valid;
            }
            Ok(vec![Value::Boolean(accept)])
        }
        FunctionBody::ScanProjection { required_fields } => {
            let mut fields = required_fields.clone();
            for key in ["tool", "status", "step", "tool_call_id"] {
                fields.push(vec![key.into()]);
            }
            for key in ["timestamp", "agent_id", "run_id"] {
                fields.push(vec!["metadata".into(), key.into()]);
            }
            Ok(vec![project_fields(&row.values[0], &fields)])
        }
    }
}

pub(super) struct Harness {
    pub plan: IncrementalDataflowPlan,
    pub executors: Vec<Incremental>,
    sources: Vec<Sources>,
    context: Context,
}

impl Harness {
    pub fn new(plan: IncrementalDataflowPlan) -> Self {
        let executors = plan
            .policies
            .iter()
            .map(|p| {
                let mut functions = Functions::default();
                for (name, function) in &p.functions {
                    let function = function.clone();
                    functions.insert_reader(name, move |row, ctx, read| {
                        invoke(&function, row, ctx, read)
                    });
                }
                Incremental::new(p.program.clone(), functions).unwrap()
            })
            .collect::<Vec<_>>();
        Self {
            sources: vec![Sources::new(); executors.len()],
            executors,
            plan,
            context: Context::default(),
        }
    }

    pub fn advance(&mut self, input: &Input) {
        self.context = Context {
            step: input.event.step,
            time: input.event.timestamp.clone(),
            parameters: BTreeMap::from([
                ("event".into(), input.event.value()),
                ("env".into(), input.environment.clone()),
            ]),
        };
        for (index, policy) in self.plan.policies.iter().enumerate() {
            let mut sources = Sources::new();
            for op in &policy.program.source.nodes {
                if let Operator::Scan {
                    stream: name,
                    status,
                    ..
                } = op
                {
                    let wanted = if *status == HistoricalStatusIr::Completed {
                        EventStatus::Completed
                    } else {
                        EventStatus::Failed
                    };
                    sources.insert(
                        stream(name, *status),
                        bag(input
                            .history
                            .iter()
                            .enumerate()
                            .filter(|(_, e)| e.tool == *name && e.status == wanted)
                            .map(|(i, e)| Row::new(i as u64, vec![e.value()]))),
                    );
                }
            }
            let changes = sources
                .iter()
                .map(|(key, rows)| {
                    (
                        key.clone(),
                        rows.difference(self.sources[index].get(key).unwrap_or(&Rows::default())),
                    )
                })
                .collect();
            let before = self.executors[index].calls.len();
            self.executors[index]
                .update(changes, self.context.clone())
                .unwrap();
            assert_eq!(
                before,
                self.executors[index].calls.len(),
                "append must not demand expressions"
            );
            self.sources[index] = sources;
        }
    }

    pub fn binding(&mut self, policy: usize, name: &str, demand: Demand) -> Result<Data> {
        let root = self.plan.policies[policy]
            .bindings
            .iter()
            .find(|b| b.name == name)
            .unwrap()
            .root;
        self.executors[policy].read(root, demand)
    }

    pub fn outcomes(&mut self) -> Vec<(Outcome, Option<DecisionIr>)> {
        let mut out = Vec::new();
        for (i, policy) in self.plan.source.bundle.policies.iter().enumerate() {
            let bindings = &self.plan.policies[i].bindings;
            let exec = &mut self.executors[i];
            let mut eval = |e: &LogicalExpr| {
                expression(
                    e,
                    &RowLayout::default(),
                    &Row::new(0, vec![]),
                    &self.context,
                    bindings,
                    &BTreeMap::new(),
                    &mut |id, demand| exec.read(id, demand),
                )?
                .boolean()
            };
            let result = (|| {
                if self.context.parameters["event"]
                    .clone()
                    .path(&["tool".into()])?
                    != Value::String(policy.trigger.tool.clone())
                {
                    return Ok(Outcome::NotApplicable);
                }
                for filter in &policy.trigger.filters {
                    if !eval(filter)? {
                        return Ok(Outcome::NotApplicable);
                    }
                }
                for requirement in &policy.requirements {
                    if !eval(&requirement.expression)? {
                        return Ok(Outcome::Fail);
                    }
                }
                Ok(Outcome::Pass)
            })();
            let outcome = match result {
                Ok(o) => o,
                Err(Fault::Missing) => Outcome::Missing,
                Err(Fault::Error(_)) => Outcome::Error,
            };
            let decision = match outcome {
                Outcome::NotApplicable => None,
                Outcome::Pass => Some(policy.effects.on_pass),
                Outcome::Fail => Some(policy.effects.on_fail),
                Outcome::Missing => Some(policy.effects.on_missing),
                Outcome::Error => Some(policy.effects.on_error),
            };
            out.push((outcome, decision));
        }
        out
    }

    pub fn decision(&mut self) -> DecisionIr {
        self.outcomes()
            .into_iter()
            .filter_map(|(_, d)| d)
            .max_by_key(|d| match d {
                DecisionIr::Allow => 0,
                DecisionIr::Warn => 1,
                DecisionIr::RequireHumanApproval => 2,
                DecisionIr::Block => 3,
            })
            .unwrap_or(self.plan.source.runtime.unmatched_tool)
    }
}
