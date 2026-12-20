use super::value::{aggregate, binary, integer, literal, unary};
use super::*;
use crate::logical_plan::ir::*;
use crate::core_ir::ir::{BinaryOpIr, CollectionQuantifierIr, OrderDirectionIr, UnaryOpIr};
use crate::logical_plan::ir::{AggregateIr, HistoricalStatusIr, PathRootIr, StableKeyIr};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default)]
struct Frame {
    aliases: BTreeMap<String, Value>,
    positions: BTreeMap<String, usize>,
    groups: BTreeMap<GroupSlotId, Value>,
    aggregates: BTreeMap<AggregateSlotId, Value>,
    projected: Option<Value>,
}

enum Data {
    Rows(Vec<Frame>),
    Value(Value),
}

impl Data {
    fn rows(self) -> EvalResult<Vec<Frame>> {
        match self {
            Self::Rows(rows) => Ok(rows),
            _ => Err(error("expected row relation")),
        }
    }
}

struct Executor<'a> {
    policy: &'a LogicalPolicyPlan,
    input: &'a Input,
    bindings: BTreeMap<String, EvalResult<Value>>,
    /// Existence results computed without evaluating ordering or projection.
    presence: BTreeMap<String, EvalResult<bool>>,
    counts: BTreeMap<String, usize>,
    active_bindings: BTreeSet<String>,
    active_nodes: BTreeSet<PlanNodeId>,
    metrics: BTreeMap<PlanNodeId, TopKMetrics>,
}

impl<'a> Executor<'a> {
    fn new(policy: &'a LogicalPolicyPlan, input: &'a Input) -> Self {
        Self {
            policy,
            input,
            bindings: BTreeMap::new(),
            presence: BTreeMap::new(),
            counts: BTreeMap::new(),
            active_bindings: BTreeSet::new(),
            active_nodes: BTreeSet::new(),
            metrics: BTreeMap::new(),
        }
    }

    fn binding(&mut self, name: &str) -> EvalResult<Value> {
        if let Some(cached) = self.bindings.get(name) {
            return cached.clone();
        }
        if !self.active_bindings.insert(name.into()) {
            return Err(error("cyclic binding"));
        }
        *self.counts.entry(name.into()).or_default() += 1;
        let result = match self
            .policy
            .bindings
            .iter()
            .find(|binding| binding.name == name)
        {
            Some(binding) => match self.node(binding.root) {
                Ok(Data::Value(value)) => Ok(value),
                Ok(Data::Rows(_)) => Err(error("binding is not materialized")),
                Err(fault) => Err(fault),
            },
            None => Err(error("unknown binding")),
        };
        self.active_bindings.remove(name);
        self.bindings.insert(name.into(), result.clone());
        result
    }

    /// `binding EXISTS`: lazy. Walks below the value-shaping operators (Sort,
    /// TopK, Limit, Project, Distinct, Materialize) and asks only whether any
    /// row survives the row-determining operators. Scalar materializations
    /// have no row notion for their consumer and evaluate fully.
    fn binding_exists(&mut self, name: &str) -> EvalResult<bool> {
        if let Some(presence) = self.presence.get(name) {
            return presence.clone();
        }
        let scalar = self
            .policy
            .bindings
            .iter()
            .find(|b| b.name == name)
            .and_then(|b| self.policy.nodes.iter().find(|n| n.id == b.root))
            .is_some_and(|n| {
                matches!(
                    n.operator,
                    LogicalOperator::Materialize {
                        mode: MaterializeMode::Scalar,
                        ..
                    }
                )
            });
        if scalar {
            let result = self.binding(name).map(|value| present(&value));
            self.presence.insert(name.into(), result.clone());
            return result;
        }
        if !self.active_bindings.insert(name.into()) {
            return Err(error("cyclic binding"));
        }
        *self.counts.entry(name.into()).or_default() += 1;
        let result = match self
            .policy
            .bindings
            .iter()
            .find(|binding| binding.name == name)
        {
            Some(binding) => self.node_nonempty(name, binding.root),
            None => Err(error("unknown binding")),
        };
        self.active_bindings.remove(name);
        self.presence.insert(name.into(), result.clone());
        result
    }

    fn node_nonempty(&mut self, name: &str, id: PlanNodeId) -> EvalResult<bool> {
        if !self.active_nodes.insert(id) {
            return Err(error("cyclic plan"));
        }
        let result = self.node_nonempty_inner(name, id);
        self.active_nodes.remove(&id);
        result
    }

    fn node_nonempty_inner(&mut self, name: &str, id: PlanNodeId) -> EvalResult<bool> {
        let Some(node) = self.policy.nodes.iter().find(|node| node.id == id) else {
            return Err(error("unknown plan node"));
        };
        match node.operator.clone() {
            LogicalOperator::Materialize {
                mode: MaterializeMode::Scalar,
                ..
            } => {
                let value = match self.operator(id, &node.operator.clone()) {
                    Ok(Data::Value(value)) => Ok(value),
                    Ok(Data::Rows(_)) => Err(error("binding is not materialized")),
                    Err(fault) => Err(fault),
                };
                self.bindings.insert(name.into(), value.clone());
                value.map(|value| present(&value))
            }
            LogicalOperator::Materialize { input, .. }
            | LogicalOperator::Project { input, .. }
            | LogicalOperator::Sort { input, .. }
            | LogicalOperator::Distinct { input } => self.node_nonempty(name, input),
            LogicalOperator::Limit { input, count }
            | LogicalOperator::TopK { input, count, .. } => {
                Ok(count > 0 && self.node_nonempty(name, input)?)
            }
            operator => Ok(!self.operator(id, &operator)?.rows()?.is_empty()),
        }
    }

    fn expression(
        &mut self,
        expression: &LogicalExpr,
        frame: &Frame,
        variables: &BTreeMap<String, Value>,
    ) -> EvalResult<Value> {
        match expression {
            LogicalExpr::Unary {
                op: op @ (UnaryOpIr::Exists | UnaryOpIr::NotExists),
                expression: inner,
            } if matches!(
                inner.as_ref(),
                LogicalExpr::Path {
                    root: PathRootIr::Binding(_),
                    segments
                } if segments.is_empty()
            ) =>
            {
                let LogicalExpr::Path {
                    root: PathRootIr::Binding(name),
                    ..
                } = inner.as_ref()
                else {
                    unreachable!("guarded by the match arm");
                };
                let exists = self.binding_exists(name)?;
                Ok(Value::Boolean(exists == (*op == UnaryOpIr::Exists)))
            }
            LogicalExpr::Literal { value } => literal(value),
            LogicalExpr::Path { root, segments } => {
                let root = match root {
                    PathRootIr::Event => self.input.event.value(),
                    PathRootIr::Environment => self.input.environment.clone(),
                    PathRootIr::Alias(name) => frame
                        .aliases
                        .get(name)
                        .cloned()
                        .ok_or_else(|| error("unknown alias"))?,
                    PathRootIr::Binding(name) => self.binding(name)?,
                    PathRootIr::Variable(name) => variables
                        .get(name)
                        .cloned()
                        .ok_or_else(|| error("unknown variable"))?,
                };
                root.path(segments)
            }
            LogicalExpr::GroupSlot { slot } => frame
                .groups
                .get(slot)
                .cloned()
                .ok_or_else(|| error("unknown group slot")),
            LogicalExpr::AggregateSlot { slot } => frame
                .aggregates
                .get(slot)
                .cloned()
                .ok_or_else(|| error("unknown aggregate slot")),
            LogicalExpr::Array { items } => {
                let mut result = Vec::new();
                for item in items {
                    result.push(self.expression(item, frame, variables)?);
                }
                Ok(Value::Array(result))
            }
            LogicalExpr::Record { fields } => {
                let mut result = BTreeMap::new();
                for field in fields {
                    result.insert(
                        field.name.clone(),
                        self.expression(&field.value, frame, variables)?,
                    );
                }
                Ok(Value::Record(result))
            }
            LogicalExpr::Unary { op, expression } => {
                unary(*op, self.expression(expression, frame, variables)?)
            }
            LogicalExpr::Binary { op, left, right } => {
                let a = self.expression(left, frame, variables)?;
                a.required()?;
                match op {
                    BinaryOpIr::And if !a.boolean()? => return Ok(Value::Boolean(false)),
                    BinaryOpIr::Or if a.boolean()? => return Ok(Value::Boolean(true)),
                    _ => {}
                }
                let b = self.expression(right, frame, variables)?;
                binary(*op, a, b)
            }
            LogicalExpr::CollectionQuantifier {
                quantifier,
                variable,
                collection,
                predicate,
            } => {
                let items = self.expression(collection, frame, variables)?.array()?;
                let mut locals = variables.clone();
                for item in items {
                    locals.insert(variable.clone(), item);
                    let pass = self.expression(predicate, frame, &locals)?.boolean()?;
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

    fn eval(&mut self, expression: &LogicalExpr, frame: &Frame) -> EvalResult<Value> {
        self.expression(expression, frame, &BTreeMap::new())
    }

    fn node(&mut self, id: PlanNodeId) -> EvalResult<Data> {
        if !self.active_nodes.insert(id) {
            return Err(error("cyclic plan"));
        }
        let result = match self.policy.nodes.iter().find(|node| node.id == id) {
            Some(node) => self.operator(id, &node.operator.clone()),
            None => Err(error("unknown plan node")),
        };
        self.active_nodes.remove(&id);
        result
    }

    fn operator(&mut self, id: PlanNodeId, operator: &LogicalOperator) -> EvalResult<Data> {
        let rows = match operator {
            LogicalOperator::Scan {
                tool,
                status,
                alias,
                required_fields,
            } => {
                let mut rows = Vec::new();
                for event in &self.input.history {
                    let wanted = match status {
                        HistoricalStatusIr::Completed => EventStatus::Completed,
                        HistoricalStatusIr::Failed => EventStatus::Failed,
                    };
                    if event.tool == *tool && event.status == wanted {
                        let value = event.value();
                        let value = required_fields.as_ref().map_or_else(
                            || value.clone(),
                            |paths| {
                                let mut paths = paths.clone();
                                for field in ["tool", "status", "step", "tool_call_id"] {
                                    paths.push(vec![field.into()]);
                                }
                                for field in ["timestamp", "agent_id", "run_id"] {
                                    paths.push(vec!["metadata".into(), field.into()]);
                                }
                                project_fields(&value, &paths)
                            },
                        );
                        rows.push(Frame {
                            aliases: BTreeMap::from([(alias.clone(), value)]),
                            ..Frame::default()
                        });
                    }
                }
                rows
            }
            LogicalOperator::BindingRef {
                binding,
                binding_name,
                binding_root,
                alias,
            } => {
                let declared = self
                    .policy
                    .bindings
                    .iter()
                    .find(|entry| entry.id == *binding)
                    .ok_or_else(|| error("unknown binding id"))?;
                if declared.name != *binding_name || declared.root != *binding_root {
                    return Err(error("inconsistent binding reference"));
                }
                self.binding(binding_name)?
                    .array()?
                    .into_iter()
                    .enumerate()
                    .map(|(position, value)| Frame {
                        aliases: BTreeMap::from([(alias.clone(), value)]),
                        positions: BTreeMap::from([(alias.clone(), position)]),
                        ..Frame::default()
                    })
                    .collect()
            }
            LogicalOperator::TemporalFilter { input, scope } => {
                let source = self.node(*input)?.rows()?;
                let mut kept = Vec::new();
                for frame in source {
                    let mut accept = true;
                    for value in frame.aliases.values() {
                        let step = value.clone().path(&["step".into()])?;
                        let in_scope = match scope {
                            LogicalTemporalScope::Before { anchor } => {
                                let end = self.eval(anchor, &frame)?;
                                binary(BinaryOpIr::Lt, step, end)?.boolean()?
                            }
                            LogicalTemporalScope::WithinSteps { steps } => {
                                let end = Value::number(self.input.event.step);
                                let lower = Value::number(
                                    BigInt::from(self.input.event.step) - BigInt::from(*steps),
                                );
                                binary(BinaryOpIr::Gte, step.clone(), lower)?.boolean()?
                                    && binary(BinaryOpIr::Lt, step, end)?.boolean()?
                            }
                            LogicalTemporalScope::WithinDuration { nanoseconds } => {
                                let width = integer(nanoseconds)?;
                                if width < BigInt::from(0) {
                                    return Err(error("negative temporal window"));
                                }
                                let ts = value
                                    .clone()
                                    .path(&["metadata".into(), "timestamp".into()])?;
                                binary(BinaryOpIr::Lt, step, Value::number(self.input.event.step))?
                                    .boolean()?
                                    && binary(
                                        BinaryOpIr::Gte,
                                        ts.clone(),
                                        Value::Timestamp(&self.input.event.timestamp - width),
                                    )?
                                    .boolean()?
                                    && binary(
                                        BinaryOpIr::Lte,
                                        ts,
                                        Value::Timestamp(self.input.event.timestamp.clone()),
                                    )?
                                    .boolean()?
                            }
                        };
                        accept &= in_scope;
                    }
                    if accept {
                        kept.push(frame);
                    }
                }
                kept
            }
            LogicalOperator::Filter {
                input, predicate, ..
            } => {
                let mut kept = Vec::new();
                for frame in self.node(*input)?.rows()? {
                    if self.eval(predicate, &frame)?.boolean()? {
                        kept.push(frame);
                    }
                }
                kept
            }
            LogicalOperator::Join {
                left,
                right,
                predicate,
            } => {
                let left_rows = self.node(*left)?.rows()?;
                let right_rows = self.node(*right)?.rows()?;
                let mut product = Vec::new();
                for left in left_rows {
                    for right in &right_rows {
                        let mut frame = left.clone();
                        frame.aliases.extend(right.aliases.clone());
                        frame.positions.extend(right.positions.clone());
                        frame.groups.extend(right.groups.clone());
                        frame.aggregates.extend(right.aggregates.clone());
                        if self.eval(predicate, &frame)?.boolean()? {
                            product.push(frame);
                        }
                    }
                }
                product
            }
            LogicalOperator::Aggregate {
                input,
                group_keys,
                aggregates,
            } => {
                let mut partitions: BTreeMap<Vec<Value>, Vec<Frame>> = BTreeMap::new();
                if group_keys.is_empty() {
                    partitions.insert(Vec::new(), Vec::new());
                }
                for frame in self.node(*input)?.rows()? {
                    let mut key = Vec::new();
                    for group in group_keys {
                        let value = self.eval(&group.expression, &frame)?;
                        value.required()?;
                        key.push(value);
                    }
                    partitions.entry(key).or_default().push(frame);
                }
                let mut result = Vec::new();
                for (key, members) in partitions {
                    let mut frame = Frame::default();
                    for (group, value) in group_keys.iter().zip(key) {
                        frame.groups.insert(group.slot, value);
                    }
                    for entry in aggregates {
                        let mut arguments = Vec::new();
                        match &entry.argument {
                            Some(argument) => {
                                for member in &members {
                                    arguments.push(self.eval(argument, member)?);
                                }
                            }
                            None if entry.function != AggregateIr::Count => {
                                return Err(error("aggregate argument required"))
                            }
                            None => {}
                        }
                        frame.aggregates.insert(
                            entry.slot,
                            aggregate(entry.function, arguments, members.len())?,
                        );
                    }
                    result.push(frame);
                }
                result
            }
            LogicalOperator::Sort { input, keys } => {
                let rows = self.node(*input)?.rows()?;
                self.sort(rows, keys)?
            }
            LogicalOperator::TopK { input, keys, count } => {
                let rows = self.node(*input)?.rows()?;
                self.top_k(id, rows, keys, *count)?
            }
            LogicalOperator::Limit { input, count } => {
                let mut rows = self.node(*input)?.rows()?;
                rows.truncate(usize::try_from(*count).unwrap_or(usize::MAX));
                rows
            }
            LogicalOperator::Project { input, expression } => {
                let mut rows = self.node(*input)?.rows()?;
                for frame in &mut rows {
                    frame.projected = Some(self.eval(expression, frame)?);
                }
                rows
            }
            LogicalOperator::Distinct { input } => {
                let mut seen = BTreeSet::new();
                let mut rows = Vec::new();
                for frame in self.node(*input)?.rows()? {
                    let value = frame
                        .projected
                        .as_ref()
                        .ok_or_else(|| error("DISTINCT before projection"))?;
                    if seen.insert(value.clone()) {
                        rows.push(frame);
                    }
                }
                rows
            }
            LogicalOperator::Materialize { input, mode, .. } => {
                let values = self
                    .node(*input)?
                    .rows()?
                    .into_iter()
                    .map(|frame| {
                        frame
                            .projected
                            .ok_or_else(|| error("materialization before projection"))
                    })
                    .collect::<EvalResult<Vec<_>>>()?;
                let value = match mode {
                    MaterializeMode::Array => Value::Array(values),
                    MaterializeMode::Scalar | MaterializeMode::OptionalSingle => {
                        if values.len() > 1 {
                            return Err(error("scalar cardinality exceeded"));
                        }
                        values.into_iter().next().unwrap_or(Value::Missing)
                    }
                };
                return Ok(Data::Value(value));
            }
        };
        Ok(Data::Rows(rows))
    }

    fn sort(&mut self, rows: Vec<Frame>, keys: &[LogicalSortKey]) -> EvalResult<Vec<Frame>> {
        let mut decorated = Vec::new();
        for row in rows {
            let mut values = Vec::new();
            for key in keys {
                let value = match &key.key {
                    LogicalSortKeyKind::Expression { expression } => self.eval(expression, &row)?,
                    LogicalSortKeyKind::Stable {
                        alias,
                        key: StableKeyIr::BindingPosition,
                    } => Value::number(
                        *row.positions
                            .get(alias)
                            .ok_or_else(|| error("unknown binding position"))?,
                    ),
                    LogicalSortKeyKind::Stable { alias, key } => {
                        let name = if *key == StableKeyIr::Step {
                            "step"
                        } else {
                            "tool_call_id"
                        };
                        row.aliases
                            .get(alias)
                            .cloned()
                            .ok_or_else(|| error("unknown alias"))?
                            .path(&[name.into()])?
                    }
                };
                value.required()?;
                values.push(value);
            }
            decorated.push((values, row));
        }
        decorated.sort_by(|(a, _), (b, _)| {
            for ((a, b), key) in a.iter().zip(b).zip(keys) {
                let ordering = if key.direction == OrderDirectionIr::Asc {
                    a.cmp(b)
                } else {
                    b.cmp(a)
                };
                if !ordering.is_eq() {
                    return ordering;
                }
            }
            std::cmp::Ordering::Equal
        });
        Ok(decorated.into_iter().map(|(_, frame)| frame).collect())
    }

    fn top_k(
        &mut self,
        id: PlanNodeId,
        rows: Vec<Frame>,
        keys: &[LogicalSortKey],
        count: u64,
    ) -> EvalResult<Vec<Frame>> {
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        let mut kept: Vec<(Vec<Value>, Frame)> = Vec::with_capacity(count.min(rows.len()));
        self.metrics.entry(id).or_default();
        for row in rows {
            self.metrics.get_mut(&id).unwrap().rows_examined += 1;
            let mut values = Vec::new();
            for key in keys {
                self.metrics.get_mut(&id).unwrap().key_evaluations += 1;
                let value = match &key.key {
                    LogicalSortKeyKind::Expression { expression } => self.eval(expression, &row)?,
                    LogicalSortKeyKind::Stable {
                        alias,
                        key: StableKeyIr::BindingPosition,
                    } => Value::number(
                        *row.positions
                            .get(alias)
                            .ok_or_else(|| error("unknown binding position"))?,
                    ),
                    LogicalSortKeyKind::Stable { alias, key } => {
                        let field = if *key == StableKeyIr::Step {
                            "step"
                        } else {
                            "tool_call_id"
                        };
                        row.aliases
                            .get(alias)
                            .cloned()
                            .ok_or_else(|| error("unknown alias"))?
                            .path(&[field.into()])?
                    }
                };
                value.required()?;
                values.push(value);
            }
            // Insert after ties to preserve input order. Even K=0 evaluates
            // every key; only the retained set, not the eager input, is bounded.
            let at = kept.partition_point(|(existing, _)| {
                for ((a, b), key) in existing.iter().zip(&values).zip(keys) {
                    let order = if key.direction == OrderDirectionIr::Asc {
                        a.cmp(b)
                    } else {
                        b.cmp(a)
                    };
                    if !order.is_eq() {
                        return order.is_lt();
                    }
                }
                true
            });
            if at < count {
                if kept.len() == count {
                    kept.pop();
                }
                kept.insert(at, (values, row));
                let stats = self.metrics.get_mut(&id).unwrap();
                stats.peak_retained_rows = stats.peak_retained_rows.max(kept.len());
            }
        }
        Ok(kept.into_iter().map(|(_, row)| row).collect())
    }

    fn policy(&mut self) -> EvalResult<Outcome> {
        if self.policy.trigger.tool != self.input.event.tool {
            return Ok(Outcome::NotApplicable);
        }
        let empty = Frame::default();
        for filter in &self.policy.trigger.filters.clone() {
            if !self.eval(filter, &empty)?.boolean()? {
                return Ok(Outcome::NotApplicable);
            }
        }
        for requirement in &self.policy.requirements.clone() {
            if !self.eval(&requirement.expression, &empty)?.boolean()? {
                return Ok(Outcome::Fail);
            }
        }
        Ok(Outcome::Pass)
    }
}

/// `EXISTS` on arrays means non-empty; on scalars it means present (`null` is present).
fn present(value: &Value) -> bool {
    match value {
        Value::Missing => false,
        Value::Array(items) => !items.is_empty(),
        _ => true,
    }
}

/// Projection retains parent shapes and present nulls. An empty path requests
/// the complete value; an empty path set requests no fields.
fn project_fields(value: &Value, paths: &[Vec<String>]) -> Value {
    if paths.iter().any(Vec::is_empty) {
        return value.clone();
    }
    match value {
        Value::Record(fields) => {
            let mut result = BTreeMap::new();
            for (name, value) in fields {
                let tails: Vec<_> = paths
                    .iter()
                    .filter(|path| path.first() == Some(name))
                    .map(|path| path[1..].to_vec())
                    .collect();
                if !tails.is_empty() {
                    result.insert(name.clone(), project_fields(value, &tails));
                }
            }
            Value::Record(result)
        }
        _ => value.clone(),
    }
}

pub(crate) fn evaluate_plan(program: &LogicalProgramPlan, input: &Input) -> Evaluation {
    evaluate_plan_with_metrics(program, input).0
}

pub(crate) fn evaluate_plan_with_metrics(
    program: &LogicalProgramPlan,
    input: &Input,
) -> (Evaluation, PlanMetrics) {
    let mut policies = Vec::new();
    let mut decision = None;
    let mut metrics = PlanMetrics::new();
    for policy in &program.bundle.policies {
        let mut executor = Executor::new(policy, input);
        let (outcome, fault) = match executor.policy() {
            Ok(outcome) => (outcome, None),
            Err(Fault::Missing) => (Outcome::Missing, Some(Fault::Missing)),
            Err(fault) => (Outcome::Error, Some(fault)),
        };
        let effect = match outcome {
            Outcome::Pass => Some(policy.effects.on_pass),
            Outcome::Fail => Some(policy.effects.on_fail),
            Outcome::Missing => Some(policy.effects.on_missing),
            Outcome::Error => Some(policy.effects.on_error),
            Outcome::NotApplicable => None,
        };
        if let Some(effect) = effect {
            decision = Some(match decision {
                Some(previous) if severity(previous) >= severity(effect) => previous,
                _ => effect,
            });
        }
        for (node, stats) in executor.metrics {
            metrics.insert((policy.policy_id.clone(), node.0), stats);
        }
        policies.push(PolicyEvaluation {
            policy_id: policy.policy_id.clone(),
            outcome,
            decision: effect,
            fault,
            binding_values: executor.bindings,
            binding_presence: executor.presence,
            binding_evaluations: executor.counts,
        });
    }
    (
        Evaluation {
            policies,
            decision: decision.unwrap_or(program.runtime.unmatched_tool),
        },
        metrics,
    )
}

pub(crate) fn evaluate_plan_binding(
    policy: &LogicalPolicyPlan,
    input: &Input,
    name: &str,
) -> BindingEvaluation {
    let mut executor = Executor::new(policy, input);
    let value = executor.binding(name);
    BindingEvaluation {
        value,
        binding_values: executor.bindings,
        binding_presence: executor.presence,
        binding_evaluations: executor.counts,
    }
}
