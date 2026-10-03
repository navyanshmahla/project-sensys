//! Test-only execution of selected physical algorithms. Does not invoke the
//! logical, incremental, or PolicyIR executors. Admission is a caller contract.
use super::{dataflow::*, ir::*};
use crate::incremental_algebra::{
    ir as a,
    test_support::{bag, error, Context, Data, OrderKey, Row, Rows},
};
use crate::incremental_plan::{
    ir::{Column, RowLayout},
    test_support::{expression, invoke},
};
use crate::logical_plan::ir::*;
use crate::optimizer::reference::{
    value::aggregate, Event, EventStatus, Exact, Fault, Input, Outcome, Value,
};
use crate::policy_ir::{AggregateIr, DecisionIr, HistoricalStatusIr};
use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};
use std::collections::{BTreeMap, BTreeSet, HashMap};

mod access;
mod maintenance;
type Result<T> = std::result::Result<T, Fault>;

#[derive(Debug, Clone, Default)]
pub(super) struct Metrics {
    pub rows_read: usize,
    pub join_pairs: usize,
    pub updates: usize,
}

#[derive(Clone, Default)]
struct Accumulator {
    count: BigInt,
    sums: Vec<Exact>,
    extrema: Vec<BTreeMap<Value, BigInt>>,
}

#[derive(Clone, Default)]
struct AccessStore {
    rows: Rows,
    hash: HashMap<Vec<Value>, Rows>,
    ordered: BTreeMap<Value, Rows>,
    latest: HashMap<Vec<Value>, Row>,
    groups: HashMap<Vec<Value>, BTreeMap<Vec<Value>, Accumulator>>,
}

#[derive(Clone, Default)]
struct Maintained {
    output: Rows,
    left: HashMap<Vec<Value>, Rows>,
    right: HashMap<Vec<Value>, Rows>,
    groups: BTreeMap<Vec<Value>, Accumulator>,
    representatives: BTreeMap<Vec<Value>, Rows>,
    ordered: Rows,
}

#[derive(Clone)]
pub(super) struct Executor {
    pub plan: PhysicalProgramPlan,
    stores: Vec<AccessStore>,
    maintained: Vec<Vec<Maintained>>,
    cache: BTreeMap<(usize, OpId, a::Demand), Result<Data>>,
    context: Context,
    pub metrics: Metrics,
    tip: Option<u64>,
}

impl Executor {
    pub fn new(plan: PhysicalProgramPlan) -> Self {
        let mut out = Self {
            stores: vec![AccessStore::default(); plan.states.len()],
            maintained: plan
                .dataflow
                .iter()
                .map(|p| vec![Maintained::default(); p.nodes.len()])
                .collect(),
            plan,
            cache: BTreeMap::new(),
            context: Context::default(),
            metrics: Metrics::default(),
            tip: None,
        };
        out.append_inner(&[]).unwrap();
        out
    }

    pub fn append(&mut self, events: &[Event]) -> Result<()> {
        // Test transaction model. A real kernel can use staged writes rather
        // than cloning; the instruction contract requires the same visibility.
        let mut next = self.clone();
        for event in events {
            if event.status == EventStatus::Proposed || next.tip.is_some_and(|s| event.step <= s) {
                return Err(error("non-admitted append"));
            }
            next.tip = Some(event.step);
        }
        next.append_inner(events)?;
        *self = next;
        Ok(())
    }

    fn append_inner(&mut self, events: &[Event]) -> Result<()> {
        self.cache.clear();
        let mut sources = vec![Rows::default(); self.stores.len()];
        for event in events {
            for route in self.plan.append.clone() {
                let status = if route.status == HistoricalStatusIr::Completed {
                    EventStatus::Completed
                } else {
                    EventStatus::Failed
                };
                if route.tool != event.tool || status != event.status {
                    continue;
                }
                for update in route.updates {
                    let row = self.append_access(update.state, event)?;
                    if let Some(row) = row {
                        sources[update.state.0 as usize] =
                            sources[update.state.0 as usize].add(&bag([row]));
                    }
                }
            }
        }
        for pi in 0..self.plan.dataflow.len() {
            let flow = self.plan.dataflow[pi].clone();
            let mut deltas = vec![Rows::default(); flow.nodes.len()];
            for id in flow.append_order {
                let node = &flow.nodes[id.0];
                let inputs = node
                    .inputs
                    .iter()
                    .map(|i| deltas[i.0].clone())
                    .collect::<Vec<_>>();
                deltas[id.0] = match &node.algorithm {
                    FlowAlgorithm::Access {
                        implementation: Algorithm::StreamScan { state },
                        ..
                    } => sources[state.0 as usize].clone(),
                    _ => self.update_node(pi, node, &inputs)?,
                };
            }
        }
        Ok(())
    }

    pub fn set_context(&mut self, input: &Input) {
        assert!(self.tip.is_none_or(|s| input.event.step > s));
        self.context = Context {
            step: input.event.step,
            time: input.event.timestamp.clone(),
            parameters: BTreeMap::from([
                ("event".into(), input.event.value()),
                ("env".into(), input.environment.clone()),
            ]),
        };
        self.cache.clear();
    }

    fn inc_id(&self, pi: usize, id: a::NodeId) -> Result<OpId> {
        self.plan.dataflow[pi]
            .nodes
            .iter()
            .find(|n| n.incremental == id)
            .map(|n| n.id)
            .ok_or_else(|| error("unknown physical binding"))
    }

    fn call(&mut self, pi: usize, f: &a::Function, row: &Row) -> Result<Vec<Value>> {
        let entry = self.plan.incremental.policies[pi].functions[&f.name].clone();
        let ctx = self.context.clone();
        invoke(&entry, row, &ctx, &mut |id, demand| {
            let id = self.inc_id(pi, id)?;
            self.read(pi, id, demand)
        })
    }

    fn expr(&mut self, pi: usize, e: &LogicalExpr, layout: &RowLayout, row: &Row) -> Result<Value> {
        let bindings = self.plan.incremental.policies[pi].bindings.clone();
        let ctx = self.context.clone();
        expression(
            e,
            layout,
            row,
            &ctx,
            &bindings,
            &BTreeMap::new(),
            &mut |id, demand| {
                let id = self.inc_id(pi, id)?;
                self.read(pi, id, demand)
            },
        )
    }

    pub fn binding(&mut self, pi: usize, name: &str, demand: a::Demand) -> Result<Data> {
        let root = self.plan.incremental.policies[pi]
            .bindings
            .iter()
            .find(|b| b.name == name)
            .unwrap()
            .root;
        let id = self.inc_id(pi, root)?;
        self.read(pi, id, demand)
    }

    fn read(&mut self, pi: usize, id: OpId, demand: a::Demand) -> Result<Data> {
        if let Some(v) = self.cache.get(&(pi, id, demand)) {
            return v.clone();
        }
        let result = self.read_uncached(pi, id, demand);
        self.cache.insert((pi, id, demand), result.clone());
        result
    }

    fn rows(&mut self, pi: usize, id: OpId) -> Result<Rows> {
        match self.read(pi, id, a::Demand::Value)? {
            Data::Rows(r) => Ok(r),
            _ => Err(error("expected physical rows")),
        }
    }

    fn read_uncached(&mut self, pi: usize, id: OpId, demand: a::Demand) -> Result<Data> {
        let node = self.plan.dataflow[pi].nodes[id.0].clone();
        let op =
            self.plan.incremental.policies[pi].program.source.nodes[node.incremental.0].clone();
        if node.maintained && !matches!(node.algorithm, FlowAlgorithm::Access { .. }) {
            if !node.retain_output {
                return Err(error("read of nonmaterialized delta output"));
            }
            let rows = self.maintained[pi][id.0].output.clone();
            return Ok(if demand == a::Demand::Presence {
                Data::Presence(rows.iter().next().is_some())
            } else {
                Data::Rows(rows)
            });
        }
        if let FlowAlgorithm::Access {
            logical,
            implementation,
        } = &node.algorithm
        {
            let rows = self.read_access(pi, *logical, implementation, &node.inputs)?;
            return Ok(if demand == a::Demand::Presence {
                Data::Presence(rows.iter().next().is_some())
            } else {
                Data::Rows(rows)
            });
        }
        if demand == a::Demand::Presence {
            let rule =
                self.plan.incremental.policies[pi].program.formulas[node.incremental.0].presence;
            return match rule {
                a::PresenceRule::Input => self.read(pi, node.inputs[0], demand),
                a::PresenceRule::InputUnlessZero => {
                    let count = match op {
                        a::Operator::TopK { count, .. } | a::Operator::Limit { count, .. } => count,
                        _ => unreachable!(),
                    };
                    if count == 0 {
                        Ok(Data::Presence(false))
                    } else {
                        self.read(pi, node.inputs[0], demand)
                    }
                }
                a::PresenceRule::EvaluateValue => {
                    let v = self.read(pi, id, a::Demand::Value)?.value()?;
                    Ok(Data::Presence(
                        !matches!(&v, Value::Missing)
                            && !matches!(&v,Value::Array(a) if a.is_empty()),
                    ))
                }
                a::PresenceRule::EvaluateRows => {
                    Ok(Data::Presence(self.rows(pi, id)?.iter().next().is_some()))
                }
            };
        }
        if let a::Operator::Materialize { mode, .. } = op {
            let values = expand(&self.rows(pi, node.inputs[0])?)?
                .into_iter()
                .map(|r| r.values[0].clone())
                .collect::<Vec<_>>();
            return Ok(Data::Value(match mode {
                a::Mode::Array => Value::Array(values),
                _ if values.len() > 1 => return Err(error("scalar cardinality exceeded")),
                _ => values.into_iter().next().unwrap_or(Value::Missing),
            }));
        }
        if matches!(op, a::Operator::BindingRef { .. }) {
            let values = self
                .read(pi, node.inputs[0], a::Demand::Value)?
                .value()?
                .array()?;
            return Ok(Data::Rows(bag(values
                .into_iter()
                .enumerate()
                .map(|(i, v)| Row::new(i as u64, vec![v])))));
        }
        let mut inputs = Vec::new();
        for input in &node.inputs {
            inputs.push(self.rows(pi, *input)?);
        }
        self.recompute(pi, &op, &inputs).map(Data::Rows)
    }

    fn recompute(&mut self, pi: usize, op: &a::Operator, inputs: &[Rows]) -> Result<Rows> {
        let first = &inputs[0];
        match op {
            a::Operator::Filter { predicate, .. } | a::Operator::ScopedFilter { predicate, .. } => {
                let mut out = Vec::new();
                for (r, w) in first.iter() {
                    if self.call(pi, predicate, r)?[0].boolean()? {
                        out.push((r.clone(), w.clone()));
                    }
                }
                Ok(Rows::from_changes(out))
            }
            a::Operator::Project { projection, .. } => {
                let mut out = Vec::new();
                for (r, w) in first.iter() {
                    let mut row = r.clone();
                    row.values = self.call(pi, projection, r)?;
                    out.push((row, w.clone()));
                }
                Ok(Rows::from_changes(out))
            }
            a::Operator::Join { predicate, .. } => {
                self.join_product(pi, predicate, first, &inputs[1])
            }
            a::Operator::Aggregate {
                keys, reductions, ..
            } => {
                let mut groups = BTreeMap::<Vec<Value>, Vec<Row>>::new();
                if keys.output == a::FunctionOutput::Tuple(0) {
                    groups.insert(vec![], vec![]);
                }
                for r in expand(first)? {
                    let key = self.call(pi, keys, &r)?;
                    for v in &key {
                        v.required()?;
                    }
                    groups.entry(key).or_default().push(r);
                }
                let mut out = Vec::new();
                for (key, rows) in groups {
                    let mut values = key.clone();
                    for red in reductions {
                        let mut args = Vec::new();
                        if let Some(f) = &red.argument {
                            for r in &rows {
                                args.push(self.call(pi, f, r)?[0].clone());
                            }
                        }
                        values.push(aggregate(red.function, args, rows.len())?);
                    }
                    out.push(group_row(key, values));
                }
                Ok(bag(out))
            }
            a::Operator::Sort {
                keys, descending, ..
            }
            | a::Operator::TopK {
                keys, descending, ..
            } => {
                let mut out = Vec::new();
                for (r, w) in first.iter() {
                    out.push((self.decorate(pi, keys, descending, r)?, w.clone()));
                }
                let sorted = Rows::from_changes(out);
                Ok(if let a::Operator::TopK { count, .. } = op {
                    prefix(&sorted, *count)
                } else {
                    sorted
                })
            }
            a::Operator::Limit { count, .. } => Ok(prefix(first, *count)),
            a::Operator::Distinct { .. } => {
                let mut seen = BTreeSet::new();
                Ok(bag(first
                    .iter()
                    .filter(|(r, _)| seen.insert(r.values.clone()))
                    .map(|(r, _)| r.clone())))
            }
            _ => Err(error("unsupported physical read instruction")),
        }
    }

    fn join_product(
        &mut self,
        pi: usize,
        f: &a::Function,
        left: &Rows,
        right: &Rows,
    ) -> Result<Rows> {
        let mut out = Vec::new();
        for (l, lw) in left.iter() {
            for (r, rw) in right.iter() {
                self.metrics.join_pairs += 1;
                let row = pair(l, r);
                if self.call(pi, f, &row)?[0].boolean()? {
                    out.push((row, lw * rw));
                }
            }
        }
        Ok(Rows::from_changes(out))
    }

    fn decorate(
        &mut self,
        pi: usize,
        f: &a::Function,
        descending: &[bool],
        r: &Row,
    ) -> Result<Row> {
        let keys = self.call(pi, f, r)?;
        let mut row = r.clone();
        row.order = keys
            .into_iter()
            .zip(descending)
            .map(|(value, d)| OrderKey {
                value,
                descending: *d,
            })
            .chain(row.order)
            .collect();
        Ok(row)
    }

    pub fn outcomes(&mut self) -> Vec<(Outcome, Option<DecisionIr>)> {
        let mut out = Vec::new();
        for (pi, policy) in self.plan.source.bundle.policies.clone().iter().enumerate() {
            let result = (|| {
                if self.context.parameters["event"]
                    .clone()
                    .path(&["tool".into()])?
                    != Value::String(policy.trigger.tool.clone())
                {
                    return Ok(Outcome::NotApplicable);
                }
                for e in &policy.trigger.filters {
                    if !self
                        .expr(pi, e, &RowLayout::default(), &Row::new(0, vec![]))?
                        .boolean()?
                    {
                        return Ok(Outcome::NotApplicable);
                    }
                }
                for r in &policy.requirements {
                    if !self
                        .expr(
                            pi,
                            &r.expression,
                            &RowLayout::default(),
                            &Row::new(0, vec![]),
                        )?
                        .boolean()?
                    {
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
            let effect = match outcome {
                Outcome::NotApplicable => None,
                Outcome::Pass => Some(policy.effects.on_pass),
                Outcome::Fail => Some(policy.effects.on_fail),
                Outcome::Missing => Some(policy.effects.on_missing),
                Outcome::Error => Some(policy.effects.on_error),
            };
            out.push((outcome, effect));
        }
        out
    }
}

fn expand(rows: &Rows) -> Result<Vec<Row>> {
    let mut out = Vec::new();
    for (r, w) in rows.iter() {
        let n = w
            .to_usize()
            .filter(|n| *n <= 100_000)
            .ok_or_else(|| error("test expansion limit"))?;
        out.extend(std::iter::repeat_n(r.clone(), n));
    }
    Ok(out)
}
fn pair(l: &Row, r: &Row) -> Row {
    Row {
        order: l.order.iter().chain(&r.order).cloned().collect(),
        identity: l.identity.iter().chain(&r.identity).copied().collect(),
        values: l.values.iter().chain(&r.values).cloned().collect(),
    }
}
fn group_row(key: Vec<Value>, values: Vec<Value>) -> Row {
    Row {
        order: key
            .into_iter()
            .map(|value| OrderKey {
                value,
                descending: false,
            })
            .collect(),
        identity: vec![],
        values,
    }
}
fn prefix(rows: &Rows, count: u64) -> Rows {
    let mut left = BigInt::from(count);
    Rows::from_changes(rows.iter().filter_map(|(r, w)| {
        let n = std::cmp::min(w, &left).clone();
        left -= &n;
        (!n.is_zero()).then(|| (r.clone(), n))
    }))
}
fn sum(a: &Exact, b: &Exact) -> Exact {
    Exact::new(
        a.numerator() * b.denominator() + b.numerator() * a.denominator(),
        a.denominator() * b.denominator(),
    )
    .unwrap()
}
fn weighted(v: &Value, w: &BigInt) -> Result<Exact> {
    if let Value::Number(n) = v {
        Exact::new(n.numerator() * w, n.denominator().clone())
    } else {
        v.required()?;
        Err(error("aggregate requires numbers"))
    }
}

impl Accumulator {
    fn update(&mut self, kinds: &[AggregateIr], args: &[Value], weight: &BigInt) -> Result<()> {
        if self.sums.is_empty() {
            self.sums = vec![Exact::integer(0); kinds.len()];
            self.extrema = vec![BTreeMap::new(); kinds.len()];
        }
        self.count += weight;
        if self.count < BigInt::zero() {
            return Err(error("negative group count"));
        }
        for (i, kind) in kinds.iter().enumerate() {
            match kind {
                AggregateIr::Count => (),
                AggregateIr::Sum => self.sums[i] = sum(&self.sums[i], &weighted(&args[i], weight)?),
                AggregateIr::Min | AggregateIr::Max => {
                    weighted(&args[i], weight)?;
                    let value = self.extrema[i].entry(args[i].clone()).or_default();
                    *value += weight;
                    if *value < BigInt::zero() {
                        return Err(error("invalid extrema retraction"));
                    }
                    self.extrema[i].retain(|_, n| !n.is_zero());
                }
            }
        }
        Ok(())
    }
    fn row(&self, key: Vec<Value>, kinds: &[AggregateIr]) -> Row {
        let mut values = key.clone();
        for (i, k) in kinds.iter().enumerate() {
            values.push(match k {
                AggregateIr::Count => Value::number(self.count.clone()),
                AggregateIr::Sum => Value::Number(
                    self.sums
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| Exact::integer(0)),
                ),
                AggregateIr::Min => self
                    .extrema
                    .get(i)
                    .and_then(|m| m.first_key_value())
                    .map(|(v, _)| v.clone())
                    .unwrap_or(Value::Missing),
                AggregateIr::Max => self
                    .extrema
                    .get(i)
                    .and_then(|m| m.last_key_value())
                    .map(|(v, _)| v.clone())
                    .unwrap_or(Value::Missing),
            });
        }
        group_row(key, values)
    }
}
