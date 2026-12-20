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
use crate::core_ir::ir::{DecisionIr};
use crate::logical_plan::ir::{AggregateIr, HistoricalStatusIr};
use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

mod access;
mod maintenance;
type Result<T> = std::result::Result<T, Fault>;

#[derive(Debug, Clone, Default)]
pub(super) struct Metrics {
    pub rows_read: usize,
    pub join_pairs: usize,
    pub updates: usize,
    pub rows_evicted: usize,
    /// Windowed-aggregate groups inspected by decisions.
    pub groups_visited: usize,
    /// Keyed buckets probed by decisions or visited by expiry sweeps.
    pub buckets_visited: usize,
}

#[derive(Clone, Default)]
struct Accumulator {
    count: BigInt,
    sums: Vec<Exact>,
    extrema: Vec<BTreeMap<Value, BigInt>>,
}

/// Source rows are append-only and never retracted, so buckets are plain
/// step-ordered vectors; integer weights live only in maintained flow state.
#[derive(Clone, Default)]
struct AccessStore {
    rows: access::Bucket,
    hash: access::KeyedBuckets,
    latest: HashMap<Vec<Value>, Row>,
    groups: HashMap<Vec<Value>, BTreeMap<Vec<Value>, Accumulator>>,
    windows: access::WindowStore,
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

/// Decision-local lazy caches. Rows are shared by reference between the
/// consumers of one decision; a new context or append discards everything.
#[derive(Clone, Default)]
struct Caches {
    rows: BTreeMap<(usize, OpId), Result<Rc<Rows>>>,
    values: BTreeMap<(usize, OpId), Result<Value>>,
    presence: BTreeMap<(usize, OpId), Result<bool>>,
}

#[derive(Clone)]
pub(super) struct Executor {
    pub plan: Rc<PhysicalProgramPlan>,
    stores: Vec<AccessStore>,
    maintained: Vec<Vec<Maintained>>,
    cache: Caches,
    context: Rc<Context>,
    pub metrics: Metrics,
    tip: Option<u64>,
    /// Newest admitted timestamp. Timestamps need not arrive in order.
    watermark: Option<BigInt>,
    /// `RUNTIME { MAX_LATENESS }`: events and proposals more than this behind
    /// the watermark are malformed. `None` is unbounded (no time expiry).
    max_lateness: Option<BigInt>,
    /// The current proposal is behind `watermark - max_lateness`.
    late_proposal: bool,
    /// Set when an append failed after admission: an internal invariant broke
    /// and the state is no longer trustworthy.
    poisoned: bool,
}

impl Executor {
    pub fn new(plan: PhysicalProgramPlan) -> Self {
        let max_lateness = plan
            .source
            .runtime
            .max_lateness
            .as_ref()
            .and_then(|ns| ns.parse().ok());
        let mut out = Self {
            stores: vec![AccessStore::default(); plan.states.len()],
            maintained: plan
                .dataflow
                .iter()
                .map(|p| vec![Maintained::default(); p.nodes.len()])
                .collect(),
            plan: Rc::new(plan),
            cache: Caches::default(),
            context: Rc::default(),
            metrics: Metrics::default(),
            tip: None,
            watermark: None,
            max_lateness,
            late_proposal: false,
            poisoned: false,
        };
        out.append_inner(&[]).unwrap();
        out
    }

    /// Admission (status, strictly increasing steps, and no event further than
    /// `max_lateness` behind the watermark) is checked for the whole batch
    /// before any state changes. Everything the planner routes to append is
    /// total over admitted events, so the apply phase cannot fault; if it
    /// does, the executor is poisoned rather than rolled back.
    pub fn append(&mut self, events: &[Event]) -> Result<()> {
        assert!(!self.poisoned, "executor poisoned by a failed append");
        let (mut tip, mut watermark) = (self.tip, self.watermark.clone());
        for event in events {
            if event.status == EventStatus::Proposed || tip.is_some_and(|s| event.step <= s) {
                return Err(error("non-admitted append"));
            }
            if self.too_late(watermark.as_ref(), &event.timestamp) {
                return Err(error("non-admitted append: later than MAX_LATENESS"));
            }
            tip = Some(event.step);
            if watermark.as_ref().is_none_or(|w| event.timestamp > *w) {
                watermark = Some(event.timestamp.clone());
            }
        }
        // The batch watermark is a sound expiry base for every event in it.
        let previous = std::mem::replace(&mut self.watermark, watermark);
        match self.append_inner(events) {
            Ok(()) => {
                self.tip = tip;
                Ok(())
            }
            Err(e) => {
                self.watermark = previous;
                self.poisoned = true;
                Err(e)
            }
        }
    }

    fn too_late(&self, watermark: Option<&BigInt>, time: &BigInt) -> bool {
        match (&self.max_lateness, watermark) {
            (Some(lateness), Some(watermark)) => *time < watermark - lateness,
            _ => false,
        }
    }

    fn append_inner(&mut self, events: &[Event]) -> Result<()> {
        self.cache = Caches::default();
        let plan = self.plan.clone();
        let mut sources = vec![Rows::default(); self.stores.len()];
        for event in events {
            for route in &plan.append {
                let status = if route.status == HistoricalStatusIr::Completed {
                    EventStatus::Completed
                } else {
                    EventStatus::Failed
                };
                if route.tool != event.tool || status != event.status {
                    continue;
                }
                for update in &route.updates {
                    if let Some(row) = self.append_access(update.state, event)? {
                        sources[update.state.0 as usize].insert_weight(row, BigInt::from(1));
                    }
                }
            }
        }
        for (pi, flow) in plan.dataflow.iter().enumerate() {
            let mut deltas = vec![Rows::default(); flow.nodes.len()];
            for id in &flow.append_order {
                let node = &flow.nodes[id.0];
                let delta = match &node.algorithm {
                    FlowAlgorithm::Access {
                        implementation: Algorithm::StreamScan { state },
                        ..
                    } => sources[state.0 as usize].clone(),
                    _ => {
                        let inputs = node.inputs.iter().map(|i| &deltas[i.0]).collect::<Vec<_>>();
                        self.update_node(pi, node, &inputs)?
                    }
                };
                deltas[id.0] = delta;
            }
        }
        Ok(())
    }

    /// Retained source rows and window entries across all stores.
    pub fn retained_rows(&self) -> usize {
        self.stores
            .iter()
            .map(|s| {
                s.rows.live().len() + s.hash.live_rows() + s.latest.len() + s.windows.live_rows()
            })
            .sum()
    }

    pub fn set_context(&mut self, input: &Input) {
        assert!(!self.poisoned, "executor poisoned by a failed append");
        assert!(self.tip.is_none_or(|s| input.event.step > s));
        self.late_proposal = self.too_late(self.watermark.as_ref(), &input.event.timestamp);
        self.context = Rc::new(Context {
            step: input.event.step,
            time: input.event.timestamp.clone(),
            parameters: BTreeMap::from([
                ("event".into(), input.event.value()),
                ("env".into(), input.environment.clone()),
            ]),
        });
        self.cache = Caches::default();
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
        let plan = self.plan.clone();
        let ctx = self.context.clone();
        let entry = &plan.incremental.policies[pi].functions[&f.name];
        invoke(entry, row, &ctx, &mut |id, demand| {
            let id = self.inc_id(pi, id)?;
            self.read(pi, id, demand)
        })
    }

    fn expr(&mut self, pi: usize, e: &LogicalExpr, layout: &RowLayout, row: &Row) -> Result<Value> {
        let plan = self.plan.clone();
        let ctx = self.context.clone();
        expression(
            e,
            layout,
            row,
            &ctx,
            &plan.incremental.policies[pi].bindings,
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

    fn operator(&self, pi: usize, id: OpId) -> &a::Operator {
        let node = &self.plan.dataflow[pi].nodes[id.0];
        &self.plan.incremental.policies[pi].program.source.nodes[node.incremental.0]
    }

    /// External/expression reads. Row results are copied out; internal
    /// consumers use `rows` and share them.
    fn read(&mut self, pi: usize, id: OpId, demand: a::Demand) -> Result<Data> {
        match demand {
            a::Demand::Presence => self.presence(pi, id).map(Data::Presence),
            a::Demand::Value => {
                if matches!(self.operator(pi, id), a::Operator::Materialize { .. }) {
                    self.value(pi, id).map(Data::Value)
                } else {
                    self.rows(pi, id).map(|r| Data::Rows((*r).clone()))
                }
            }
        }
    }

    fn rows(&mut self, pi: usize, id: OpId) -> Result<Rc<Rows>> {
        if let Some(v) = self.cache.rows.get(&(pi, id)) {
            return v.clone();
        }
        let result = self.rows_uncached(pi, id).map(Rc::new);
        self.cache.rows.insert((pi, id), result.clone());
        result
    }

    fn value(&mut self, pi: usize, id: OpId) -> Result<Value> {
        if let Some(v) = self.cache.values.get(&(pi, id)) {
            return v.clone();
        }
        let result = self.value_uncached(pi, id);
        self.cache.values.insert((pi, id), result.clone());
        result
    }

    fn presence(&mut self, pi: usize, id: OpId) -> Result<bool> {
        if let Some(v) = self.cache.presence.get(&(pi, id)) {
            return v.clone();
        }
        let result = self.presence_uncached(pi, id);
        self.cache.presence.insert((pi, id), result.clone());
        result
    }

    fn value_uncached(&mut self, pi: usize, id: OpId) -> Result<Value> {
        let plan = self.plan.clone();
        let node = &plan.dataflow[pi].nodes[id.0];
        let a::Operator::Materialize { mode, .. } = self.operator(pi, id) else {
            return Err(error("expected a materialized value"));
        };
        let mode = *mode;
        let input = self.rows(pi, node.inputs[0])?;
        let values = expand(&input)?
            .into_iter()
            .map(|r| r.values[0].clone())
            .collect::<Vec<_>>();
        Ok(match mode {
            a::Mode::Array => Value::Array(values),
            _ if values.len() > 1 => return Err(error("scalar cardinality exceeded")),
            _ => values.into_iter().next().unwrap_or(Value::Missing),
        })
    }

    fn presence_uncached(&mut self, pi: usize, id: OpId) -> Result<bool> {
        let plan = self.plan.clone();
        let node = &plan.dataflow[pi].nodes[id.0];
        if node.maintained && !matches!(node.algorithm, FlowAlgorithm::Access { .. }) {
            if !node.retain_output {
                return Err(error("read of nonmaterialized delta output"));
            }
            return Ok(!self.maintained[pi][id.0].output.is_empty());
        }
        if matches!(node.algorithm, FlowAlgorithm::Access { .. }) {
            return Ok(!self.rows(pi, id)?.is_empty());
        }
        let rule = plan.incremental.policies[pi].program.formulas[node.incremental.0].presence;
        match rule {
            a::PresenceRule::Input => self.presence(pi, node.inputs[0]),
            a::PresenceRule::InputUnlessZero => {
                let count = match self.operator(pi, id) {
                    a::Operator::TopK { count, .. } | a::Operator::Limit { count, .. } => *count,
                    _ => unreachable!(),
                };
                if count == 0 {
                    Ok(false)
                } else {
                    self.presence(pi, node.inputs[0])
                }
            }
            a::PresenceRule::EvaluateValue => {
                let v = self.value(pi, id)?;
                Ok(!matches!(&v, Value::Missing) && !matches!(&v, Value::Array(a) if a.is_empty()))
            }
            a::PresenceRule::EvaluateRows => Ok(!self.rows(pi, id)?.is_empty()),
        }
    }

    fn rows_uncached(&mut self, pi: usize, id: OpId) -> Result<Rows> {
        let plan = self.plan.clone();
        let node = &plan.dataflow[pi].nodes[id.0];
        let op = &plan.incremental.policies[pi].program.source.nodes[node.incremental.0];
        if node.maintained && !matches!(node.algorithm, FlowAlgorithm::Access { .. }) {
            if !node.retain_output {
                return Err(error("read of nonmaterialized delta output"));
            }
            return Ok(self.maintained[pi][id.0].output.clone());
        }
        if let FlowAlgorithm::Access {
            logical,
            implementation,
        } = &node.algorithm
        {
            return self.read_access(pi, *logical, implementation, &node.inputs);
        }
        if matches!(op, a::Operator::Materialize { .. }) {
            return Err(error("materialized values are not rows"));
        }
        if matches!(op, a::Operator::BindingRef { .. }) {
            let values = self.value(pi, node.inputs[0])?.array()?;
            return Ok(bag(values
                .into_iter()
                .enumerate()
                .map(|(i, v)| Row::new(i as u64, vec![v]))));
        }
        let mut inputs = Vec::new();
        for input in &node.inputs {
            inputs.push(self.rows(pi, *input)?);
        }
        let refs = inputs.iter().map(|r| &**r).collect::<Vec<_>>();
        self.recompute(pi, op, &refs)
    }

    fn recompute(&mut self, pi: usize, op: &a::Operator, inputs: &[&Rows]) -> Result<Rows> {
        let first = inputs[0];
        match op {
            a::Operator::Filter { predicate, .. } | a::Operator::ScopedFilter { predicate, .. } => {
                let mut out = Rows::default();
                for (r, w) in first.iter() {
                    if self.call(pi, predicate, r)?[0].boolean()? {
                        out.insert_weight(r.clone(), w.clone());
                    }
                }
                Ok(out)
            }
            a::Operator::Project { projection, .. } => {
                let mut out = Rows::default();
                for (r, w) in first.iter() {
                    let mut row = r.clone();
                    row.values = self.call(pi, projection, r)?;
                    out.insert_weight(row, w.clone());
                }
                Ok(out)
            }
            a::Operator::Join { predicate, .. } => {
                let mut out = Rows::default();
                self.join_into(pi, predicate, first, inputs[1], &mut out)?;
                Ok(out)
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
                let mut sorted = Rows::default();
                for (r, w) in first.iter() {
                    sorted.insert_weight(self.decorate(pi, keys, descending, r)?, w.clone());
                }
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

    fn join_into(
        &mut self,
        pi: usize,
        f: &a::Function,
        left: &Rows,
        right: &Rows,
        out: &mut Rows,
    ) -> Result<()> {
        for (l, lw) in left.iter() {
            for (r, rw) in right.iter() {
                self.metrics.join_pairs += 1;
                let row = pair(l, r);
                if self.call(pi, f, &row)?[0].boolean()? {
                    out.insert_weight(row, lw * rw);
                }
            }
        }
        Ok(())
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

    /// Whether the current proposal was refused as too late; `outcomes` then
    /// returns the runtime `malformed_event` decision for every policy.
    pub fn late_proposal(&self) -> bool {
        self.late_proposal
    }

    pub fn outcomes(&mut self) -> Vec<(Outcome, Option<DecisionIr>)> {
        let plan = self.plan.clone();
        if self.late_proposal {
            let decision = plan.source.runtime.malformed_event;
            return plan
                .source
                .bundle
                .policies
                .iter()
                .map(|_| (Outcome::Error, Some(decision)))
                .collect();
        }
        let mut out = Vec::new();
        for (pi, policy) in plan.source.bundle.policies.iter().enumerate() {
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
