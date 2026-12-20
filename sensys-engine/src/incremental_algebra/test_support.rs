//! Executable mathematics for tests only. Snapshot walks operators directly;
//! Incremental interprets derived equations. Neither calls the other evaluator.
use super::{ir::*, validate::validate, weights::ZSet};
use crate::optimizer::reference::{Exact, Fault, Value};
use crate::logical_plan::ir::{AggregateIr, HistoricalStatusIr};
use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(crate) type Result<T> = std::result::Result<T, Fault>;
pub(crate) fn error(s: &str) -> Fault {
    Fault::Error(s.into())
}
pub(super) fn number(v: &Value) -> Result<&Exact> {
    match v {
        Value::Number(n) => Ok(n),
        Value::Missing => Err(Fault::Missing),
        _ => Err(error("expected number")),
    }
}
pub(super) fn truth(v: &Value) -> Result<bool> {
    match v {
        Value::Boolean(b) => Ok(*b),
        Value::Missing => Err(Fault::Missing),
        _ => Err(error("expected boolean")),
    }
}
pub(super) fn add(a: &Exact, b: &Exact) -> Exact {
    Exact::new(
        a.numerator() * b.denominator() + b.numerator() * a.denominator(),
        a.denominator() * b.denominator(),
    )
    .unwrap()
}
pub(super) fn scale(a: &Exact, weight: &BigInt) -> Exact {
    Exact::new(a.numerator() * weight, a.denominator().clone()).unwrap()
}
pub(super) fn present(value: &Value) -> bool {
    match value {
        Value::Missing => false,
        Value::Array(a) => !a.is_empty(),
        _ => true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrderKey {
    pub value: Value,
    pub descending: bool,
}
impl Ord for OrderKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.descending.cmp(&other.descending).then_with(|| {
            if self.descending {
                other.value.cmp(&self.value)
            } else {
                self.value.cmp(&other.value)
            }
        })
    }
}
impl PartialOrd for OrderKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Row {
    pub order: Vec<OrderKey>,
    pub identity: Vec<u64>,
    pub values: Vec<Value>,
}
impl Row {
    pub fn new(id: u64, values: Vec<Value>) -> Self {
        Self {
            order: vec![OrderKey {
                value: Value::number(id),
                descending: false,
            }],
            identity: vec![id],
            values,
        }
    }
}
pub(crate) type Rows = ZSet<Row>;
pub(crate) type Sources = BTreeMap<(String, String), Rows>;
pub(crate) fn stream(name: &str, status: HistoricalStatusIr) -> (String, String) {
    (
        name.into(),
        match status {
            HistoricalStatusIr::Completed => "completed",
            HistoricalStatusIr::Failed => "failed",
        }
        .into(),
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Context {
    pub step: u64,
    pub time: BigInt,
    pub parameters: BTreeMap<String, Value>,
}
pub(crate) type Reader<'a> = dyn FnMut(NodeId, Demand) -> Result<Data> + 'a;
type Callback = Arc<dyn Fn(&Row, &Context, &mut Reader<'_>) -> Result<Vec<Value>>>;
#[derive(Clone, Default)]
pub(crate) struct Functions(pub BTreeMap<String, Callback>);
impl Functions {
    pub fn insert(
        &mut self,
        name: &str,
        f: impl Fn(&[Value], &Context) -> Result<Vec<Value>> + 'static,
    ) {
        self.insert_reader(name, move |row, ctx, _| f(&row.values, ctx));
    }
    pub fn insert_reader(
        &mut self,
        name: &str,
        f: impl Fn(&Row, &Context, &mut Reader<'_>) -> Result<Vec<Value>> + 'static,
    ) {
        self.0.insert(name.into(), Arc::new(f));
    }
    fn call(
        &self,
        f: &Function,
        row: &Row,
        ctx: &Context,
        read: &mut Reader<'_>,
    ) -> Result<Vec<Value>> {
        if row.values.len() != f.input_width {
            return Err(error("function input width"));
        }
        let out = self
            .0
            .get(&f.name)
            .ok_or_else(|| error("unknown function"))?(row, ctx, read)?;
        let width = match f.output {
            FunctionOutput::Tuple(n) => n,
            _ => 1,
        };
        if out.len() != width {
            return Err(error("function output width"));
        }
        if f.output == FunctionOutput::Predicate {
            truth(&out[0])?;
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Data {
    Rows(Rows),
    Value(Value),
    Presence(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ObservationChange {
    Rows {
        old: Rows,
        delta: Rows,
    },
    Replacement {
        old: Result<Data>,
        new: Result<Data>,
    },
}

impl ObservationChange {
    pub fn reconstruct(self) -> Result<Data> {
        match self {
            Self::Rows { old, delta } => Ok(Data::Rows(old.applied(&delta).map_err(error)?)),
            Self::Replacement { new, .. } => new,
        }
    }
}
impl Data {
    fn rows(self) -> Result<Rows> {
        match self {
            Self::Rows(rows) => Ok(rows),
            _ => Err(error("expected rows")),
        }
    }
    pub fn value(self) -> Result<Value> {
        match self {
            Self::Value(value) => Ok(value),
            _ => Err(error("expected value")),
        }
    }
}

pub(crate) fn bag(rows: impl IntoIterator<Item = Row>) -> Rows {
    Rows::from_changes(rows.into_iter().map(|r| (r, BigInt::from(1))))
}
fn expand(rows: &Rows) -> Result<Vec<Row>> {
    let mut out = Vec::new();
    for (row, weight) in rows.iter() {
        let n = weight
            .to_usize()
            .filter(|n| *n <= 10000)
            .ok_or_else(|| error("test snapshot expansion limit"))?;
        out.extend(std::iter::repeat_n(row.clone(), n));
    }
    Ok(out)
}
fn paired(a: &Row, b: &Row) -> Row {
    Row {
        order: a.order.iter().chain(&b.order).cloned().collect(),
        identity: a.identity.iter().chain(&b.identity).copied().collect(),
        values: a.values.iter().chain(&b.values).cloned().collect(),
    }
}
fn in_scope(row: &Row, step: usize, time: usize, scope: &Scope, ctx: &Context) -> Result<bool> {
    let s = number(&row.values[step])?;
    let end = Exact::integer(ctx.step);
    if s >= &end {
        return Ok(false);
    }
    Ok(match scope {
        Scope::Before => true,
        Scope::WithinSteps(n) => s >= &Exact::integer(BigInt::from(ctx.step) - BigInt::from(*n)),
        Scope::WithinTime(n) => {
            let t = match &row.values[time] {
                Value::Timestamp(t) => t,
                Value::Missing => return Err(Fault::Missing),
                _ => return Err(error("expected timestamp")),
            };
            t <= &ctx.time && t >= &(&ctx.time - n)
        }
    })
}
fn materialize(rows: Vec<Row>, mode: Mode) -> Result<Value> {
    let mut values: Vec<_> = rows.into_iter().map(|mut r| r.values.remove(0)).collect();
    match mode {
        Mode::Array => Ok(Value::Array(values)),
        _ if values.len() > 1 => Err(error("scalar cardinality exceeded")),
        _ => Ok(values.pop().unwrap_or(Value::Missing)),
    }
}

/// Independent full recomputation: list-based operators, without delta recipes.
pub(super) struct Snapshot<'a> {
    pub graph: &'a Graph,
    pub sources: &'a Sources,
    pub ctx: &'a Context,
    pub functions: &'a Functions,
    pub calls: Vec<String>,
}
impl<'a> Snapshot<'a> {
    pub fn new(
        graph: &'a Graph,
        sources: &'a Sources,
        ctx: &'a Context,
        functions: &'a Functions,
    ) -> Self {
        Self {
            graph,
            sources,
            ctx,
            functions,
            calls: vec![],
        }
    }
    fn call(&mut self, f: &Function, row: &Row) -> Result<Vec<Value>> {
        self.calls.push(f.name.clone());
        let functions = self.functions.clone();
        let ctx = self.ctx.clone();
        functions.call(f, row, &ctx, &mut |id, demand| self.read(id, demand))
    }
    pub fn read(&mut self, id: NodeId, demand: Demand) -> Result<Data> {
        let op = self
            .graph
            .nodes
            .get(id.0)
            .ok_or_else(|| error("unknown node"))?
            .clone();
        if demand == Demand::Presence {
            return match op {
                Operator::Project { input, .. }
                | Operator::Sort { input, .. }
                | Operator::Distinct { input }
                | Operator::Materialize {
                    input,
                    mode: Mode::Array | Mode::OptionalSingle,
                } => self.read(input, Demand::Presence),
                Operator::Limit { input, count } | Operator::TopK { input, count, .. } => {
                    if count == 0 {
                        Ok(Data::Presence(false))
                    } else {
                        self.read(input, Demand::Presence)
                    }
                }
                Operator::Materialize {
                    mode: Mode::Scalar, ..
                } => Ok(Data::Presence(present(
                    &self.read(id, Demand::Value)?.value()?,
                ))),
                _ => Ok(Data::Presence(!self.rows(id)?.is_empty())),
            };
        }
        if let Operator::Materialize { input, mode } = op {
            return Ok(Data::Value(materialize(self.rows(input)?, mode)?));
        }
        Ok(Data::Rows(bag(self.rows(id)?)))
    }
    fn rows(&mut self, id: NodeId) -> Result<Vec<Row>> {
        let op = self.graph.nodes[id.0].clone();
        Ok(match op {
            Operator::Scan {
                stream: name,
                status,
                ..
            } => expand(
                &self
                    .sources
                    .get(&stream(&name, status))
                    .cloned()
                    .unwrap_or_default(),
            )?,
            Operator::BindingRef { input } => {
                let Value::Array(values) = self.read(input, Demand::Value)?.value()? else {
                    return Err(error("expected binding array"));
                };
                values
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| Row::new(i as u64, vec![v]))
                    .collect()
            }
            Operator::TemporalFilter {
                input,
                step_column,
                time_column,
                scope,
            } => {
                let mut out = vec![];
                for row in self.rows(input)? {
                    if in_scope(&row, step_column, time_column, &scope, self.ctx)? {
                        out.push(row);
                    }
                }
                out
            }
            Operator::Filter { input, predicate } | Operator::ScopedFilter { input, predicate } => {
                let mut out = vec![];
                for row in self.rows(input)? {
                    if truth(&self.call(&predicate, &row)?[0])? {
                        out.push(row);
                    }
                }
                out
            }
            Operator::Project { input, projection } => {
                let mut out = vec![];
                for mut row in self.rows(input)? {
                    row.values = self.call(&projection, &row)?;
                    out.push(row);
                }
                out
            }
            Operator::Join {
                left,
                right,
                predicate,
            } => {
                let a = self.rows(left)?;
                let b = self.rows(right)?;
                let mut out = vec![];
                for l in &a {
                    for r in &b {
                        let row = paired(l, r);
                        if truth(&self.call(&predicate, &row)?[0])? {
                            out.push(row);
                        }
                    }
                }
                out
            }
            Operator::Aggregate {
                input,
                keys,
                reductions,
            } => {
                let mut groups: BTreeMap<Vec<Value>, Vec<Row>> = BTreeMap::new();
                if keys.output == FunctionOutput::Tuple(0) {
                    groups.insert(vec![], vec![]);
                }
                for row in self.rows(input)? {
                    let key = self.call(&keys, &row)?;
                    if key.contains(&Value::Missing) {
                        return Err(Fault::Missing);
                    }
                    groups.entry(key).or_default().push(row);
                }
                let mut out = vec![];
                for (key, members) in groups {
                    let mut values = key.clone();
                    for r in &reductions {
                        let mut arguments = vec![];
                        if let Some(arg) = &r.argument {
                            for row in &members {
                                arguments.push(self.call(arg, row)?[0].clone());
                            }
                        }
                        let nums = arguments
                            .iter()
                            .map(|v| match v {
                                Value::Missing => Err(Fault::Missing),
                                Value::Number(n) => Ok(n.clone()),
                                _ => Err(error("aggregate requires numbers")),
                            })
                            .collect::<Result<Vec<_>>>()?;
                        values.push(match r.function {
                            AggregateIr::Count => Value::number(members.len()),
                            AggregateIr::Sum => Value::Number(
                                nums.iter().fold(Exact::integer(0), |a, b| add(&a, b)),
                            ),
                            AggregateIr::Min => nums
                                .into_iter()
                                .min()
                                .map(Value::Number)
                                .unwrap_or(Value::Missing),
                            AggregateIr::Max => nums
                                .into_iter()
                                .max()
                                .map(Value::Number)
                                .unwrap_or(Value::Missing),
                        });
                    }
                    out.push(Row {
                        order: key
                            .into_iter()
                            .map(|value| OrderKey {
                                value,
                                descending: false,
                            })
                            .collect(),
                        identity: vec![],
                        values,
                    });
                }
                out
            }
            Operator::Sort {
                input,
                keys,
                descending,
            }
            | Operator::TopK {
                input,
                keys,
                descending,
                ..
            } => {
                let mut keyed = vec![];
                for mut row in self.rows(input)? {
                    let k = self.call(&keys, &row)?;
                    if k.contains(&Value::Missing) {
                        return Err(Fault::Missing);
                    }
                    row.order = k
                        .into_iter()
                        .zip(&descending)
                        .map(|(value, d)| OrderKey {
                            value,
                            descending: *d,
                        })
                        .chain(row.order)
                        .collect();
                    keyed.push(row);
                }
                keyed.sort();
                if let Operator::TopK { count, .. } = self.graph.nodes[id.0] {
                    keyed.truncate(count.try_into().unwrap_or(usize::MAX));
                }
                keyed
            }
            Operator::Limit { input, count } => {
                let mut rows = self.rows(input)?;
                rows.truncate(count.try_into().unwrap_or(usize::MAX));
                rows
            }
            Operator::Distinct { input } => {
                let mut seen = BTreeSet::new();
                self.rows(input)?
                    .into_iter()
                    .filter(|r| seen.insert(r.values.clone()))
                    .collect()
            }
            Operator::Materialize { .. } => return Err(error("value used as rows")),
        })
    }
}

/// Separate equation interpreter. Its old/new caches are segregated by demand;
/// updating an input never invokes callbacks or surfaces computation faults.
pub(crate) struct Incremental {
    pub program: Program,
    pub functions: Functions,
    pub old: Sources,
    pub new: Sources,
    pub old_context: Context,
    pub context: Context,
    cache: BTreeMap<(Version, NodeId, Demand), Result<Data>>,
    pub calls: Vec<String>,
}
impl Incremental {
    pub fn new(program: Program, functions: Functions) -> Result<Self> {
        validate(&program).map_err(|s| error(&s))?;
        Ok(Self {
            program,
            functions,
            old: Sources::new(),
            new: Sources::new(),
            old_context: Context::default(),
            context: Context::default(),
            cache: BTreeMap::new(),
            calls: vec![],
        })
    }
    pub fn update(&mut self, changes: Sources, context: Context) -> Result<()> {
        let mut next = self.new.clone();
        for (key, delta) in changes {
            let source = self
                .program
                .source
                .nodes
                .iter()
                .find_map(|op| match op {
                    Operator::Scan {
                        stream: name,
                        status,
                        width,
                    } if stream(name, *status) == key => Some(*width),
                    _ => None,
                })
                .ok_or_else(|| error("unknown stream"))?;
            if delta.iter().any(|(r, _)| r.values.len() != source) {
                return Err(error("source row width"));
            }
            let value = next
                .get(&key)
                .cloned()
                .unwrap_or_default()
                .applied(&delta)
                .map_err(error)?;
            next.insert(key, value);
        }
        let same_history = next == self.new;
        let previous_cache = std::mem::take(&mut self.cache);
        for ((version, node, demand), result) in previous_cache {
            if version == Version::New {
                self.cache
                    .insert((Version::Old, node, demand), result.clone());
                if same_history && !self.program.formulas[node.0].context_dependent {
                    self.cache.insert((Version::New, node, demand), result);
                }
            }
        }
        self.old = std::mem::replace(&mut self.new, next);
        self.old_context = std::mem::replace(&mut self.context, context);
        Ok(())
    }
    fn call(&mut self, f: &Function, row: &Row, version: Version) -> Result<Vec<Value>> {
        let ctx = if version == Version::Old {
            &self.old_context
        } else {
            &self.context
        };
        let ctx = ctx.clone();
        let functions = self.functions.clone();
        self.calls.push(f.name.clone());
        functions.call(f, row, &ctx, &mut |id, demand| self.at(id, demand, version))
    }
    pub fn read(&mut self, id: NodeId, demand: Demand) -> Result<Data> {
        self.at(id, demand, Version::New)
    }

    pub fn transition(&mut self, id: NodeId, demand: Demand) -> ObservationChange {
        let old = self.at(id, demand, Version::Old);
        let new = self.at(id, demand, Version::New);
        match (&old, &new) {
            (Ok(Data::Rows(a)), Ok(Data::Rows(b))) => ObservationChange::Rows {
                old: a.clone(),
                delta: b.difference(a),
            },
            _ => ObservationChange::Replacement { old, new },
        }
    }
    fn at(&mut self, id: NodeId, demand: Demand, version: Version) -> Result<Data> {
        if let Some(value) = self.cache.get(&(version, id, demand)) {
            return value.clone();
        }
        let result = self.compute(id, demand, version);
        self.cache.insert((version, id, demand), result.clone());
        result
    }
    fn rows(&mut self, id: NodeId, version: Version) -> Result<Rows> {
        self.at(id, Demand::Value, version)?.rows()
    }
    fn compute(&mut self, id: NodeId, demand: Demand, version: Version) -> Result<Data> {
        let spec = self
            .program
            .formulas
            .get(id.0)
            .ok_or_else(|| error("unknown node"))?
            .clone();
        let op = self.program.source.nodes[id.0].clone();
        if demand == Demand::Presence {
            return match spec.presence {
                PresenceRule::Input => self.at(op.inputs()[0], Demand::Presence, version),
                PresenceRule::InputUnlessZero => {
                    let count = match op {
                        Operator::Limit { count, .. } | Operator::TopK { count, .. } => count,
                        _ => unreachable!(),
                    };
                    if count == 0 {
                        Ok(Data::Presence(false))
                    } else {
                        self.at(op.inputs()[0], Demand::Presence, version)
                    }
                }
                PresenceRule::EvaluateValue => Ok(Data::Presence(present(
                    &self.at(id, Demand::Value, version)?.value()?,
                ))),
                PresenceRule::EvaluateRows => Ok(Data::Presence(
                    self.rows(id, version)?.iter().next().is_some(),
                )),
            };
        }
        if let Operator::Scan {
            stream: name,
            status,
            ..
        } = &op
        {
            let input = if version == Version::Old {
                &self.old
            } else {
                &self.new
            };
            return Ok(Data::Rows(
                input
                    .get(&stream(name, *status))
                    .cloned()
                    .unwrap_or_default(),
            ));
        }
        if let Operator::Materialize { input, mode } = op {
            let rows = expand(&self.rows(input, version)?)?;
            // This is an output replacement, never a weighted Fault/Missing token.
            let values: Vec<_> = rows.into_iter().map(|r| r.values[0].clone()).collect();
            let value = match mode {
                Mode::Array => Value::Array(values),
                _ if values.len() > 1 => return Err(error("scalar cardinality exceeded")),
                _ => values.into_iter().next().unwrap_or(Value::Missing),
            };
            return Ok(Data::Value(value));
        }
        if let Operator::BindingRef { input } = op {
            let Value::Array(items) = self.at(input, Demand::Value, version)?.value()? else {
                return Err(error("expected binding array"));
            };
            return Ok(Data::Rows(bag(items
                .into_iter()
                .enumerate()
                .map(|(i, v)| Row::new(i as u64, vec![v])))));
        }
        if version == Version::New {
            if let Recipe::Equation(eq) = &spec.recipe {
                let previous = self.rows(id, Version::Old)?;
                let delta = self.equation(&op, eq)?;
                return Ok(Data::Rows(previous.applied(&delta).map_err(error)?));
            }
            if let Recipe::GroupReplacement { updates } = &spec.recipe {
                return Ok(Data::Rows(self.group_update(&op, updates)?));
            }
            if spec.recipe == Recipe::DistinctReplacement {
                return Ok(Data::Rows(self.distinct_update(&op)?));
            }
        }
        let mut inputs = vec![];
        for input in op.inputs() {
            inputs.push(self.rows(input, version)?);
        }
        Ok(Data::Rows(self.apply(&op, inputs, version)?))
    }
    fn equation(&mut self, op: &Operator, eq: &Equation) -> Result<Rows> {
        match eq {
            Equation::Input { port, version } => {
                let id = *op
                    .inputs()
                    .get(*port)
                    .ok_or_else(|| error("invalid equation port"))?;
                if *version == Version::Delta {
                    let next = self.rows(id, Version::New)?;
                    Ok(next.difference(&self.rows(id, Version::Old)?))
                } else {
                    self.rows(id, *version)
                }
            }
            Equation::Apply(args) => {
                let mut inputs = vec![];
                for arg in args {
                    inputs.push(self.equation(op, arg)?);
                }
                self.apply(op, inputs, Version::New)
            }
            Equation::Add(terms) => {
                let mut out = Rows::default();
                for term in terms {
                    out = out.add(&self.equation(op, term)?);
                }
                Ok(out)
            }
            Equation::Negate(term) => Ok(self.equation(op, term)?.negate()),
        }
    }
    fn apply(&mut self, op: &Operator, inputs: Vec<Rows>, version: Version) -> Result<Rows> {
        let first = &inputs[0];
        match op {
            Operator::Filter { predicate, .. } | Operator::ScopedFilter { predicate, .. } => {
                let mut out = vec![];
                for (r, w) in first.iter() {
                    if truth(&self.call(predicate, r, version)?[0])? {
                        out.push((r.clone(), w.clone()));
                    }
                }
                Ok(Rows::from_changes(out))
            }
            Operator::Project { projection, .. } => {
                let mut out = vec![];
                for (r, w) in first.iter() {
                    let mut row = r.clone();
                    row.values = self.call(projection, r, version)?;
                    out.push((row, w.clone()));
                }
                Ok(Rows::from_changes(out))
            }
            Operator::Join { predicate, .. } => {
                let mut out = vec![];
                for (l, lw) in first.iter() {
                    for (r, rw) in inputs[1].iter() {
                        let row = paired(l, r);
                        if truth(&self.call(predicate, &row, version)?[0])? {
                            out.push((row, lw * rw));
                        }
                    }
                }
                Ok(Rows::from_changes(out))
            }
            Operator::TemporalFilter {
                step_column,
                time_column,
                scope,
                ..
            } => {
                let ctx = if version == Version::Old {
                    &self.old_context
                } else {
                    &self.context
                };
                let mut out = vec![];
                for (r, w) in first.iter() {
                    if in_scope(r, *step_column, *time_column, scope, ctx)? {
                        out.push((r.clone(), w.clone()));
                    }
                }
                Ok(Rows::from_changes(out))
            }
            Operator::Aggregate {
                keys, reductions, ..
            } => self.reduce(first, keys, reductions, version),
            Operator::Sort {
                keys, descending, ..
            }
            | Operator::TopK {
                keys, descending, ..
            } => {
                let mut out = vec![];
                for (row, w) in first.iter() {
                    let values = self.call(keys, row, version)?;
                    if values.contains(&Value::Missing) {
                        return Err(Fault::Missing);
                    }
                    let mut next = row.clone();
                    next.order = values
                        .into_iter()
                        .zip(descending)
                        .map(|(value, d)| OrderKey {
                            value,
                            descending: *d,
                        })
                        .chain(next.order)
                        .collect();
                    out.push((next, w.clone()));
                }
                let sorted = Rows::from_changes(out);
                match op {
                    Operator::TopK { count, .. } => Ok(prefix(&sorted, *count)),
                    _ => Ok(sorted),
                }
            }
            Operator::Limit { count, .. } => Ok(prefix(first, *count)),
            Operator::Distinct { .. } => {
                let mut seen = BTreeSet::new();
                Ok(bag(first
                    .iter()
                    .filter(|(r, _)| seen.insert(r.values.clone()))
                    .map(|(r, _)| r.clone())))
            }
            _ => Err(error("operator is not a relational kernel")),
        }
    }
    fn partitions(
        &mut self,
        rows: &Rows,
        keys: &Function,
        version: Version,
    ) -> Result<BTreeMap<Vec<Value>, Rows>> {
        let mut groups = BTreeMap::new();
        if keys.output == FunctionOutput::Tuple(0) {
            groups.insert(vec![], Rows::default());
        }
        for (r, w) in rows.iter() {
            let key = self.call(keys, r, version)?;
            if key.contains(&Value::Missing) {
                return Err(Fault::Missing);
            }
            let previous = groups.entry(key).or_insert_with(Rows::default);
            *previous = previous.add(&Rows::from_changes([(r.clone(), w.clone())]));
        }
        Ok(groups)
    }
    fn reduce(
        &mut self,
        rows: &Rows,
        keys: &Function,
        reductions: &[Reduction],
        version: Version,
    ) -> Result<Rows> {
        let groups = self.partitions(rows, keys, version)?;
        let mut out = vec![];
        for (key, members) in groups {
            out.push(self.reduce_group(key, &members, reductions, version)?);
        }
        Ok(bag(out))
    }
    fn reduce_group(
        &mut self,
        key: Vec<Value>,
        rows: &Rows,
        reductions: &[Reduction],
        version: Version,
    ) -> Result<Row> {
        let mut values = key.clone();
        for reduction in reductions {
            let mut total = Exact::integer(0);
            let mut count = BigInt::zero();
            let mut extrema = BTreeSet::new();
            let mut arguments = Vec::new();
            for (row, weight) in rows.iter() {
                count += weight;
                if let Some(arg) = &reduction.argument {
                    arguments.push((self.call(arg, row, version)?[0].clone(), weight));
                }
            }
            for (value, weight) in arguments {
                let n = match value {
                    Value::Number(n) => n,
                    Value::Missing => return Err(Fault::Missing),
                    _ => return Err(error("aggregate requires numbers")),
                };
                total = add(&total, &scale(&n, weight));
                extrema.insert(n);
            }
            values.push(match reduction.function {
                AggregateIr::Count => Value::number(count),
                AggregateIr::Sum => Value::Number(total),
                AggregateIr::Min => extrema
                    .first()
                    .cloned()
                    .map(Value::Number)
                    .unwrap_or(Value::Missing),
                AggregateIr::Max => extrema
                    .last()
                    .cloned()
                    .map(Value::Number)
                    .unwrap_or(Value::Missing),
            });
        }
        Ok(Row {
            order: key
                .into_iter()
                .map(|value| OrderKey {
                    value,
                    descending: false,
                })
                .collect(),
            identity: vec![],
            values,
        })
    }
    fn group_update(&mut self, op: &Operator, updates: &[AggregateUpdate]) -> Result<Rows> {
        let Operator::Aggregate {
            input,
            keys,
            reductions,
        } = op
        else {
            unreachable!()
        };
        let old = self.rows(*input, Version::Old)?;
        let new = self.rows(*input, Version::New)?;
        let changes = self.partitions(&new.difference(&old), keys, Version::New)?;
        let old_groups = self.partitions(&old, keys, Version::Old)?;
        let new_groups = self.partitions(&new, keys, Version::New)?;
        let mut result = vec![];
        for (key, members) in &new_groups {
            let old_members = old_groups.get(key).cloned().unwrap_or_default();
            let old_result =
                self.reduce_group(key.clone(), &old_members, reductions, Version::Old)?;
            let Some(delta) = changes.get(key) else {
                result.push(old_result);
                continue;
            };
            if updates
                .iter()
                .all(|r| matches!(r, AggregateUpdate::CountDelta | AggregateUpdate::SumDelta))
            {
                // COUNT/SUM are linear; update values rather than adding result rows.
                let contribution =
                    self.reduce_group(key.clone(), delta, reductions, Version::New)?;
                let mut row = old_result;
                for i in key.len()..row.values.len() {
                    row.values[i] = Value::Number(add(
                        number(&row.values[i])?,
                        number(&contribution.values[i])?,
                    ));
                }
                result.push(row);
            } else {
                result.push(self.reduce_group(key.clone(), members, reductions, Version::New)?);
            }
        }
        Ok(bag(result))
    }
    fn distinct_update(&mut self, op: &Operator) -> Result<Rows> {
        let input = op.inputs()[0];
        let old = self.rows(input, Version::Old)?;
        let new = self.rows(input, Version::New)?;
        let mut counts: BTreeMap<Vec<Value>, BigInt> = BTreeMap::new();
        for (r, w) in old.iter() {
            *counts.entry(r.values.clone()).or_default() += w;
        }
        for (r, w) in new.difference(&old).iter() {
            *counts.entry(r.values.clone()).or_default() += w;
        }
        let mut seen = BTreeSet::new();
        Ok(bag(new
            .iter()
            .filter(|(r, _)| counts[&r.values] > BigInt::zero() && seen.insert(r.values.clone()))
            .map(|(r, _)| r.clone())))
    }
}

fn prefix(rows: &Rows, count: u64) -> Rows {
    let mut remaining = BigInt::from(count);
    Rows::from_changes(rows.iter().filter_map(|(row, weight)| {
        let taken = std::cmp::min(weight, &remaining).clone();
        remaining -= &taken;
        (!taken.is_zero()).then(|| (row.clone(), taken))
    }))
}

/// Demand harness: a logical expression can short-circuit without reading a
/// binding. It models observations, not policy effect/ALLOW/BLOCK orchestration.
pub(super) enum Observation {
    Bool(bool),
    Read(NodeId, Demand),
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
    Quantify {
        node: NodeId,
        kind: crate::core_ir::ir::CollectionQuantifierIr,
        predicate: fn(&Value) -> Result<bool>,
    },
}
impl Observation {
    pub fn evaluate(&self, read: &mut impl FnMut(NodeId, Demand) -> Result<Data>) -> Result<bool> {
        match self {
            Self::Bool(b) => Ok(*b),
            Self::Read(id, demand) => match read(*id, *demand)? {
                Data::Presence(b) => Ok(b),
                Data::Value(v) => truth(&v),
                _ => Err(error("expected observation value")),
            },
            Self::And(a, b) => Ok(a.evaluate(read)? && b.evaluate(read)?),
            Self::Or(a, b) => Ok(a.evaluate(read)? || b.evaluate(read)?),
            Self::Quantify {
                node,
                kind,
                predicate,
            } => {
                use crate::core_ir::ir::CollectionQuantifierIr::{All, Any};
                let Value::Array(items) = read(*node, Demand::Value)?.value()? else {
                    return Err(error("expected array"));
                };
                for value in items {
                    let matched = predicate(&value)?;
                    if *kind == All && !matched {
                        return Ok(false);
                    }
                    if *kind != All && matched {
                        return Ok(*kind == Any);
                    }
                }
                Ok(*kind != Any)
            }
        }
    }
}
