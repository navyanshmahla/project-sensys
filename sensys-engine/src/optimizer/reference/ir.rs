use super::value::{aggregate, binary, integer, literal, unary};
use super::*;
use crate::policy_ir::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default)]
struct Row {
    aliases: BTreeMap<String, Value>,
    positions: BTreeMap<String, usize>,
    substitutions: Vec<(ExprIr, Value)>,
}

struct Interpreter<'a> {
    policy: &'a PolicyRuleV2Ir,
    input: &'a Input,
    cache: BTreeMap<String, EvalResult<Value>>,
    /// Existence results computed without evaluating ordering or projection.
    presence: BTreeMap<String, EvalResult<bool>>,
    counts: BTreeMap<String, usize>,
    active: BTreeSet<String>,
}

impl<'a> Interpreter<'a> {
    fn new(policy: &'a PolicyRuleV2Ir, input: &'a Input) -> Self {
        Self {
            policy,
            input,
            cache: BTreeMap::new(),
            presence: BTreeMap::new(),
            counts: BTreeMap::new(),
            active: BTreeSet::new(),
        }
    }

    /// `binding EXISTS`: lazy. Only the stages that decide whether a row
    /// survives run (sources, scope, joins, WHERE, grouping, HAVING); ordering
    /// keys and the SELECT projection are never evaluated. A scalar aggregate
    /// query has no row notion for its consumer, so it evaluates fully.
    fn binding_exists(&mut self, name: &str) -> EvalResult<bool> {
        if let Some(presence) = self.presence.get(name) {
            return presence.clone();
        }
        if self
            .policy
            .bindings
            .iter()
            .any(|b| b.name == name && b.query.select.mode == SelectModeIr::Scalar)
        {
            let result = self.binding(name).map(|value| present(&value));
            self.presence.insert(name.into(), result.clone());
            return result;
        }
        if !self.active.insert(name.into()) {
            return Err(error("cyclic binding"));
        }
        *self.counts.entry(name.into()).or_default() += 1;
        let result = match self.policy.bindings.iter().find(|b| b.name == name) {
            Some(binding) => self
                .query_rows(&binding.query.clone())
                .map(|(rows, _)| !rows.is_empty()),
            None => Err(error("unknown binding")),
        };
        self.active.remove(name);
        self.presence.insert(name.into(), result.clone());
        result
    }

    fn binding(&mut self, name: &str) -> EvalResult<Value> {
        if let Some(value) = self.cache.get(name) {
            return value.clone();
        }
        if !self.active.insert(name.into()) {
            return Err(error("cyclic binding"));
        }
        *self.counts.entry(name.into()).or_default() += 1;
        let result = match self.policy.bindings.iter().find(|b| b.name == name) {
            Some(binding) => self.query(&binding.query.clone()),
            None => Err(error("unknown binding")),
        };
        self.active.remove(name);
        self.cache.insert(name.into(), result.clone());
        result
    }

    fn expr(
        &mut self,
        expr: &ExprIr,
        row: &Row,
        vars: &BTreeMap<String, Value>,
    ) -> EvalResult<Value> {
        if let Some((_, value)) = row.substitutions.iter().find(|(key, _)| key == expr) {
            return Ok(value.clone());
        }
        match expr {
            ExprIr::Literal { value } => literal(value),
            ExprIr::Path { root, segments } => {
                let value = match root {
                    PathRootIr::Event => self.input.event.value(),
                    PathRootIr::Environment => self.input.environment.clone(),
                    PathRootIr::Alias(name) => row
                        .aliases
                        .get(name)
                        .cloned()
                        .ok_or_else(|| error("unknown alias"))?,
                    PathRootIr::Binding(name) => self.binding(name)?,
                    PathRootIr::Variable(name) => vars
                        .get(name)
                        .cloned()
                        .ok_or_else(|| error("unknown variable"))?,
                };
                value.path(segments)
            }
            ExprIr::Array { items } => items
                .iter()
                .map(|e| self.expr(e, row, vars))
                .collect::<EvalResult<Vec<_>>>()
                .map(Value::Array),
            ExprIr::Record { fields } => fields
                .iter()
                .map(|f| Ok((f.name.clone(), self.expr(&f.value, row, vars)?)))
                .collect::<EvalResult<BTreeMap<_, _>>>()
                .map(Value::Record),
            ExprIr::Unary {
                op: op @ (UnaryOpIr::Exists | UnaryOpIr::NotExists),
                expr: inner,
            } if matches!(
                inner.as_ref(),
                ExprIr::Path {
                    root: PathRootIr::Binding(_),
                    segments
                } if segments.is_empty()
            ) =>
            {
                let ExprIr::Path {
                    root: PathRootIr::Binding(name),
                    ..
                } = inner.as_ref()
                else {
                    unreachable!("guarded by the match arm");
                };
                let exists = self.binding_exists(name)?;
                Ok(Value::Boolean(exists == (*op == UnaryOpIr::Exists)))
            }
            ExprIr::Unary { op, expr } => unary(*op, self.expr(expr, row, vars)?),
            ExprIr::Binary { op, left, right } => {
                let left = self.expr(left, row, vars)?;
                left.required()?;
                if *op == BinaryOpIr::And && !left.boolean()? {
                    return Ok(Value::Boolean(false));
                }
                if *op == BinaryOpIr::Or && left.boolean()? {
                    return Ok(Value::Boolean(true));
                }
                binary(*op, left, self.expr(right, row, vars)?)
            }
            ExprIr::Aggregate { .. } => Err(error("aggregate outside group")),
            ExprIr::CollectionQuantifier {
                quantifier,
                variable,
                collection,
                predicate,
            } => {
                let values = self.expr(collection, row, vars)?.array()?;
                for value in values {
                    let mut local = vars.clone();
                    local.insert(variable.clone(), value);
                    let passed = self.expr(predicate, row, &local)?.boolean()?;
                    match (quantifier, passed) {
                        (CollectionQuantifierIr::All, false)
                        | (CollectionQuantifierIr::None, true) => return Ok(Value::Boolean(false)),
                        (CollectionQuantifierIr::Any, true) => return Ok(Value::Boolean(true)),
                        _ => {}
                    }
                }
                Ok(Value::Boolean(*quantifier != CollectionQuantifierIr::Any))
            }
        }
    }

    fn eval(&mut self, expr: &ExprIr, row: &Row) -> EvalResult<Value> {
        self.expr(expr, row, &BTreeMap::new())
    }

    fn relation(
        &mut self,
        relation: &RelationIr,
        default: Option<&TemporalScopeIr>,
    ) -> EvalResult<Vec<Row>> {
        let values = match &relation.source {
            RelationSourceIr::Binding { name } => self.binding(name)?.array()?,
            RelationSourceIr::ToolStream { tool, status } => {
                let mut values = Vec::new();
                for event in &self.input.history {
                    let status_matches = matches!(
                        (status, event.status),
                        (HistoricalStatusIr::Completed, EventStatus::Completed)
                            | (HistoricalStatusIr::Failed, EventStatus::Failed)
                    );
                    if event.tool != *tool || !status_matches {
                        continue;
                    }
                    let in_scope = match relation.temporal.as_ref().or(default) {
                        None => true,
                        Some(TemporalScopeIr::Before { anchor }) => {
                            let anchor = self.eval(anchor, &Row::default())?;
                            binary(BinaryOpIr::Lt, Value::number(event.step), anchor)?.boolean()?
                        }
                        Some(TemporalScopeIr::WithinSteps { steps }) => {
                            event.step < self.input.event.step
                                && self.input.event.step - event.step <= *steps
                        }
                        Some(TemporalScopeIr::WithinDuration { nanoseconds }) => {
                            let width = integer(nanoseconds)?;
                            if width < BigInt::from(0) {
                                return Err(error("negative temporal window"));
                            }
                            event.step < self.input.event.step
                                && event.timestamp <= self.input.event.timestamp
                                && event.timestamp >= &self.input.event.timestamp - width
                        }
                    };
                    if in_scope {
                        values.push(event.value());
                    }
                }
                values
            }
        };
        Ok(values
            .into_iter()
            .enumerate()
            .map(|(position, value)| Row {
                aliases: BTreeMap::from([(relation.alias.clone(), value)]),
                positions: BTreeMap::from([(relation.alias.clone(), position)]),
                substitutions: Vec::new(),
            })
            .collect())
    }

    fn query(&mut self, query: &QueryIr) -> EvalResult<Value> {
        let (rows, grouped) = self.query_rows(query)?;
        self.query_finish(query, rows, grouped)
    }

    /// Row-determining stages: sources, scope, joins, WHERE, grouping, HAVING.
    fn query_rows(&mut self, query: &QueryIr) -> EvalResult<(Vec<Row>, bool)> {
        let mut rows = self.relation(&query.from, query.temporal.as_ref())?;
        for join in &query.joins {
            let right = self.relation(&join.relation, query.temporal.as_ref())?;
            let mut joined = Vec::new();
            for left in &rows {
                for right in &right {
                    let mut row = left.clone();
                    row.aliases.extend(right.aliases.clone());
                    row.positions.extend(right.positions.clone());
                    if self.eval(&join.on, &row)?.boolean()? {
                        joined.push(row);
                    }
                }
            }
            rows = joined;
        }
        for filter in &query.filters {
            let mut kept = Vec::new();
            for row in rows {
                if self.eval(filter, &row)?.boolean()? {
                    kept.push(row);
                }
            }
            rows = kept;
        }

        let mut aggregates = Vec::new();
        collect_aggregates(&query.select.value, &mut aggregates);
        if let Some(having) = &query.having {
            collect_aggregates(having, &mut aggregates);
        }
        for order in &query.order_by {
            collect_aggregates(&order.expr, &mut aggregates);
        }
        let grouped = !query.group_by.is_empty() || !aggregates.is_empty();
        if grouped {
            let mut groups: BTreeMap<Vec<Value>, Vec<Row>> = BTreeMap::new();
            if query.group_by.is_empty() {
                groups.insert(Vec::new(), Vec::new());
            }
            for row in rows {
                let mut keys = Vec::new();
                for key in &query.group_by {
                    let value = self.eval(key, &row)?;
                    value.required()?;
                    keys.push(value);
                }
                groups.entry(keys).or_default().push(row);
            }
            rows = Vec::new();
            for (keys, members) in groups {
                let mut row = Row::default();
                row.substitutions
                    .extend(query.group_by.iter().cloned().zip(keys));
                // All aggregate calls belong to the group stage, even if a
                // later HAVING/selection expression would short-circuit.
                for expression in &aggregates {
                    if let ExprIr::Aggregate { function, argument } = expression {
                        let mut values = Vec::new();
                        if let Some(argument) = argument {
                            for member in &members {
                                values.push(self.eval(argument, member)?);
                            }
                        } else if *function != AggregateIr::Count {
                            return Err(error("aggregate argument required"));
                        }
                        row.substitutions.push((
                            expression.clone(),
                            aggregate(*function, values, members.len())?,
                        ));
                    }
                }
                rows.push(row);
            }
        }
        if let Some(having) = &query.having {
            let mut kept = Vec::new();
            for row in rows {
                if self.eval(having, &row)?.boolean()? {
                    kept.push(row);
                }
            }
            rows = kept;
        }
        Ok((rows, grouped))
    }

    /// Value-determining stages: ordering, selection, projection, cardinality.
    fn query_finish(
        &mut self,
        query: &QueryIr,
        rows: Vec<Row>,
        grouped: bool,
    ) -> EvalResult<Value> {
        let mut decorated = Vec::new();
        for row in rows {
            let mut keys = Vec::new();
            for order in &query.order_by {
                let value = self.eval(&order.expr, &row)?;
                value.required()?;
                keys.push((value, order.direction));
            }
            if !query.group_by.is_empty() {
                for group in &query.group_by {
                    keys.push((self.eval(group, &row)?, OrderDirectionIr::Asc));
                }
            } else if !grouped {
                for key in &query.stable_tie_breakers {
                    let value = match key.key {
                        StableKeyIr::BindingPosition => Value::number(
                            *row.positions
                                .get(&key.alias)
                                .ok_or_else(|| error("unknown binding position"))?,
                        ),
                        StableKeyIr::Step | StableKeyIr::ToolCallId => {
                            let field = if key.key == StableKeyIr::Step {
                                "step"
                            } else {
                                "tool_call_id"
                            };
                            row.aliases
                                .get(&key.alias)
                                .cloned()
                                .ok_or_else(|| error("unknown alias"))?
                                .path(&[field.into()])?
                        }
                    };
                    value.required()?;
                    keys.push((value, key.direction));
                }
            }
            decorated.push((keys, row));
        }
        decorated.sort_by(|(a, _), (b, _)| {
            a.iter()
                .zip(b)
                .map(|((a, direction), (b, _))| {
                    if *direction == OrderDirectionIr::Asc {
                        a.cmp(b)
                    } else {
                        b.cmp(a)
                    }
                })
                .find(|order| !order.is_eq())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if matches!(
            query.select.mode,
            SelectModeIr::First | SelectModeIr::Latest
        ) {
            decorated.truncate(1);
        }
        let mut values = Vec::new();
        for (_, row) in decorated {
            let value = self.eval(&query.select.value, &row)?;
            if query.select.mode != SelectModeIr::Distinct || !values.contains(&value) {
                values.push(value);
            }
        }
        match query.select.mode {
            SelectModeIr::All | SelectModeIr::Distinct => Ok(Value::Array(values)),
            SelectModeIr::Latest | SelectModeIr::First => {
                Ok(values.into_iter().next().unwrap_or(Value::Missing))
            }
            SelectModeIr::Scalar => match values.len() {
                0 => Ok(Value::Missing),
                1 => Ok(values.remove(0)),
                _ => Err(error("scalar cardinality exceeded")),
            },
        }
    }

    fn policy(&mut self) -> EvalResult<Outcome> {
        if self.policy.trigger.tool != self.input.event.tool {
            return Ok(Outcome::NotApplicable);
        }
        for filter in &self.policy.trigger.filters.clone() {
            if !self.eval(filter, &Row::default())?.boolean()? {
                return Ok(Outcome::NotApplicable);
            }
        }
        for requirement in &self.policy.requirements.clone() {
            if !self.eval(requirement, &Row::default())?.boolean()? {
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

fn collect_aggregates(expr: &ExprIr, result: &mut Vec<ExprIr>) {
    match expr {
        ExprIr::Aggregate { .. } => {
            if !result.contains(expr) {
                result.push(expr.clone());
            }
        }
        ExprIr::Array { items } => {
            for item in items {
                collect_aggregates(item, result);
            }
        }
        ExprIr::Record { fields } => {
            for field in fields {
                collect_aggregates(&field.value, result);
            }
        }
        ExprIr::Unary { expr, .. } => collect_aggregates(expr, result),
        ExprIr::Binary { left, right, .. } => {
            collect_aggregates(left, result);
            collect_aggregates(right, result);
        }
        ExprIr::CollectionQuantifier {
            collection,
            predicate,
            ..
        } => {
            collect_aggregates(collection, result);
            collect_aggregates(predicate, result);
        }
        ExprIr::Literal { .. } | ExprIr::Path { .. } => {}
    }
}

pub(crate) fn evaluate_ir(program: &CompiledPolicyProgramIr, input: &Input) -> Evaluation {
    let mut policies = Vec::new();
    let mut selected = None;
    for policy in &program.bundle.policies {
        let mut interpreter = Interpreter::new(policy, input);
        let (outcome, fault) = match interpreter.policy() {
            Ok(outcome) => (outcome, None),
            Err(Fault::Missing) => (Outcome::Missing, Some(Fault::Missing)),
            Err(fault) => (Outcome::Error, Some(fault)),
        };
        let decision = match outcome {
            Outcome::NotApplicable => None,
            Outcome::Pass => Some(policy.effects.on_pass),
            Outcome::Fail => Some(policy.effects.on_fail),
            Outcome::Missing => Some(policy.effects.on_missing),
            Outcome::Error => Some(policy.effects.on_error),
        };
        if let Some(decision) = decision {
            if selected.is_none_or(|previous| severity(decision) > severity(previous)) {
                selected = Some(decision);
            }
        }
        policies.push(PolicyEvaluation {
            policy_id: policy.policy_id.clone(),
            outcome,
            decision,
            fault,
            binding_values: interpreter.cache,
            binding_presence: interpreter.presence,
            binding_evaluations: interpreter.counts,
        });
    }
    Evaluation {
        policies,
        decision: selected.unwrap_or(program.runtime.unmatched_tool),
    }
}

/// Force exactly one binding and its dependencies, without evaluating triggers
/// or requirements. This uses a new cache, just like a new decision.
pub(crate) fn evaluate_ir_binding(
    policy: &PolicyRuleV2Ir,
    input: &Input,
    name: &str,
) -> BindingEvaluation {
    let mut interpreter = Interpreter::new(policy, input);
    let value = interpreter.binding(name);
    BindingEvaluation {
        value,
        binding_values: interpreter.cache,
        binding_presence: interpreter.presence,
        binding_evaluations: interpreter.counts,
    }
}
