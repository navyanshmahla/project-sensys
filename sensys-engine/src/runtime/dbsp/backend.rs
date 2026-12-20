//! The DBSP backend: relations live in a DBSP circuit, and each decision
//! runs the reference evaluator with every scan reading only the rows it
//! can need (`compile` says which).
//!
//! Appending an event is one DBSP transaction: the event enters every
//! relation it belongs to, and rows that just left every window are
//! retracted. The circuit's output changes are applied to `views`, plain
//! maps a decision reads without touching the circuit.

use super::compile::{compile, Plan, Relation, Retention};
use super::data::{encode_key, Entry, Stored};
use crate::core_ir::eval::admit::{malformed, Malformed, Tip};
use crate::core_ir::eval::{evaluate_closed, evaluate_over, matches_all, Rows};
use crate::core_ir::ir::NodeId;
use crate::core_ir::{CoreEvaluation, CoreEvent, CoreInput, CoreProgram, Registry};
use crate::optimizer::reference::{Exact, Value};
use crate::runtime::{Backend, Context};
use dbsp::typed_batch::IndexedZSetReader;
use dbsp::utils::Tup2;
use dbsp::{DBSPHandle, OrdIndexedZSet, OutputHandle, RootCircuit, Runtime, ZSetHandle};
use num_bigint::BigInt;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

type Indexed = OrdIndexedZSet<Tup2<String, u32>, Entry>;

/// One relation of one session.
#[derive(Default)]
struct Partition {
    /// By step, which is log order.
    rows: BTreeMap<u64, Held>,
    by_key: HashMap<Vec<u8>, BTreeSet<u64>>,
    unkeyed: BTreeSet<u64>,
    /// Kept only for duration retention.
    by_time: BTreeSet<(BigInt, u64)>,
    /// Per key, the running sum of each of the relation's `sums`.
    sums: HashMap<Vec<u8>, Vec<Running>>,
}

/// The sum of one row path over the rows under one key.
#[derive(Clone)]
struct Running {
    total: Exact,
    /// Rows whose value is not a number; the total says nothing then.
    others: usize,
}

struct Held {
    event: CoreEvent,
    key: Option<Vec<u8>>,
}

pub(crate) struct DbspBackend {
    plan: Plan,
    circuit: DBSPHandle,
    input: ZSetHandle<Entry>,
    output: OutputHandle<Indexed>,
    views: HashMap<(String, u32), Partition>,
    tips: BTreeMap<String, Tip>,
    /// Aggregates answered from running totals, for tests and reports.
    answered: Cell<u64>,
}

fn build(circuit: &mut RootCircuit) -> anyhow::Result<(ZSetHandle<Entry>, OutputHandle<Indexed>)> {
    let (entries, input) = circuit.add_input_zset::<Entry>();
    let indexed = entries.map_index(|e| (Tup2(e.row.session.clone(), e.relation), e.clone()));
    Ok((input, indexed.output()))
}

impl DbspBackend {
    pub(crate) fn new(program: &CoreProgram, registry: &Registry) -> Result<Self, String> {
        // One worker: a transaction carries one event, and more workers
        // only add hand-off cost.
        let (circuit, (input, output)) =
            Runtime::init_circuit(1, build).map_err(|e| format!("dbsp: {e}"))?;
        Ok(Self {
            plan: compile(program, registry),
            circuit,
            input,
            output,
            views: HashMap::new(),
            tips: BTreeMap::new(),
            answered: Cell::new(0),
        })
    }

    /// Runs the pushed changes through the circuit and applies what comes
    /// out to the views.
    fn commit(&mut self) {
        self.circuit.transaction().expect("the dbsp circuit failed");
        for (Tup2(session, relation), entry, weight) in self.output.consolidate().iter() {
            let retention = &self.plan.relations[relation as usize].retention;
            let timed = matches!(retention, Retention::Nanos(_));
            let slot = (session, relation);
            let step = entry.row.step;
            if weight > 0 {
                let kind = &self.plan.relations[relation as usize].kind;
                let event = entry.row.event(kind).expect("a stored row decodes");
                let partition = self.views.entry(slot).or_default();
                if timed {
                    partition.by_time.insert((event.time.clone(), step));
                }
                let key = entry.keyed.then_some(entry.key);
                match &key {
                    Some(key) => partition.by_key.entry(key.clone()).or_default().insert(step),
                    None => partition.unkeyed.insert(step),
                };
                if let Some(key) = &key {
                    count(partition, &self.plan.relations[relation as usize], key, &event, true);
                }
                partition.rows.insert(step, Held { event, key });
            } else if let Some(partition) = self.views.get_mut(&slot) {
                if let Some(held) = partition.rows.remove(&step) {
                    partition.by_time.remove(&(held.event.time.clone(), step));
                    match held.key {
                        Some(key) => {
                            count(partition, &self.plan.relations[relation as usize], &key, &held.event, false);
                            if let Some(steps) = partition.by_key.get_mut(&key) {
                                steps.remove(&step);
                                if steps.is_empty() {
                                    partition.by_key.remove(&key);
                                    partition.sums.remove(&key);
                                }
                            }
                        }
                        None => {
                            partition.unkeyed.remove(&step);
                        }
                    }
                }
                if partition.rows.is_empty() {
                    self.views.remove(&slot);
                }
            }
        }
    }
}

/// Adds a row to, or takes it out of, the running sums under its key.
fn count(partition: &mut Partition, relation: &Relation, key: &[u8], event: &CoreEvent, added: bool) {
    if relation.sums.is_empty() {
        return;
    }
    let fresh = Running { total: Exact::integer(0), others: 0 };
    let sums = partition.sums.entry(key.to_vec()).or_insert_with(|| vec![fresh; relation.sums.len()]);
    for (running, path) in sums.iter_mut().zip(&relation.sums) {
        match (event.value.clone().path(path), added) {
            (Ok(Value::Number(n)), true) => running.total = running.total.add(&n),
            (Ok(Value::Number(n)), false) => running.total = running.total.add(&n.negate()),
            (_, true) => running.others += 1,
            (_, false) => running.others -= 1,
        }
    }
}

/// The entry a row has in `relation`.
fn entry(session: &str, index: usize, relation: &Relation, event: &CoreEvent) -> Entry {
    let key = relation.path.as_ref().and_then(|path| match event.value.clone().path(path) {
        Ok(Value::Missing) | Err(_) => None,
        Ok(value) => Some(encode_key(&[value])),
    });
    held(session, index, key.as_ref(), event)
}

fn held(session: &str, index: usize, key: Option<&Vec<u8>>, event: &CoreEvent) -> Entry {
    Entry {
        relation: index as u32,
        keyed: key.is_some(),
        key: key.cloned().unwrap_or_default(),
        row: Stored::new(session, event),
    }
}

/// The steps of the rows no decision can see any more.
fn expired(partition: &Partition, retention: &Retention, tip: &Tip) -> Vec<u64> {
    match (retention, tip.last_step, &tip.watermark) {
        (Retention::Steps(steps), Some(last), _) => partition
            .rows
            .keys()
            .take_while(|step| step.saturating_add(*steps) <= last)
            .copied()
            .collect(),
        (Retention::Nanos(behind), _, Some(newest)) => {
            let oldest = newest - behind;
            partition
                .by_time
                .iter()
                .take_while(|(time, _)| *time < oldest)
                .map(|(_, step)| *step)
                .collect()
        }
        _ => Vec::new(),
    }
}

/// One decision's view of a session: each scan's rows, by its key when it
/// has one.
struct Lookup<'a> {
    backend: &'a DbspBackend,
    cx: &'a Context,
    input: &'a CoreInput,
    session: &'a str,
}

impl<'a> Lookup<'a> {
    /// A scan's rows in this session, and the key this decision looks up,
    /// when it has one.
    fn find(&self, rule: usize, node: NodeId) -> Option<(&'a Partition, Option<Vec<u8>>)> {
        let scan = self.backend.plan.rules[rule].iter().find(|scan| scan.node == node)?;
        let partition = self.backend.views.get(&(self.session.to_string(), scan.relation as u32))?;
        let rule = &self.cx.program.rules[rule];
        let closed = |expr| evaluate_closed(rule, &self.cx.registry, self.input, expr).ok();
        let anchored = match &scan.anchor {
            Some(anchor) => matches!(closed(anchor), Some(Value::Number(_))),
            None => true,
        };
        let wanted = scan
            .probe
            .as_ref()
            .filter(|_| anchored)
            .and_then(closed)
            .filter(|value| *value != Value::Missing);
        Some((partition, wanted.map(|value| encode_key(&[value]))))
    }
}

impl Rows for Lookup<'_> {
    fn scan(&self, rule: usize, node: NodeId) -> Vec<&CoreEvent> {
        let Some((partition, key)) = self.find(rule, node) else {
            return Vec::new();
        };
        match key {
            Some(key) => {
                let keyed = partition.by_key.get(&key);
                let steps: BTreeSet<u64> =
                    keyed.into_iter().flatten().chain(&partition.unkeyed).copied().collect();
                steps.iter().map(|step| &partition.rows[step].event).collect()
            }
            None => partition.rows.values().map(|row| &row.event).collect(),
        }
    }

    fn aggregate(&self, rule: usize, node: NodeId) -> Option<BTreeMap<u32, Value>> {
        let total = self.backend.plan.totals[rule].iter().find(|total| total.node == node)?;
        let (partition, key) = self.find(rule, total.scan)?;
        // A row without a key value would have faulted in the filter.
        if !partition.unkeyed.is_empty() {
            return None;
        }
        let key = key?;
        let rows = partition.by_key.get(&key)?.len();
        let sums = partition.sums.get(&key);
        let mut result = BTreeMap::new();
        for call in &total.calls {
            let sum = match call.sum {
                Some(index) => Some(sums.map(|sums| &sums[index]).filter(|sum| sum.others == 0)?),
                None => None,
            };
            let function = self.cx.registry.aggregate(&call.function)?;
            result.insert(call.slot, function.given_totals(rows, sum.map(|sum| &sum.total))?);
        }
        self.backend.answered.set(self.backend.answered.get() + 1);
        Some(result)
    }
}

#[cfg(test)]
impl DbspBackend {
    /// Rows held across all sessions and relations.
    pub(crate) fn held(&self) -> usize {
        self.views.values().map(|p| p.rows.len()).sum()
    }

    /// Aggregates answered from running totals so far.
    pub(crate) fn answered(&self) -> u64 {
        self.answered.get()
    }
}

impl Backend for DbspBackend {
    fn append(&mut self, cx: &Context, session: &str, event: CoreEvent) -> Result<(), Vec<Malformed>> {
        let tip = self.tips.entry(session.into()).or_default();
        tip.admit(&cx.program, &event)?;
        for (index, relation) in self.plan.relations.iter().enumerate() {
            if relation.kind == event.kind && matches_all(&event.value, &relation.matching) {
                self.input.push(entry(session, index, relation, &event), 1);
            }
            let Some(partition) = self.views.get(&(session.to_string(), index as u32)) else {
                continue;
            };
            for step in expired(partition, &relation.retention, tip) {
                let row = &partition.rows[&step];
                self.input.push(held(session, index, row.key.as_ref(), &row.event), -1);
            }
        }
        self.commit();
        Ok(())
    }

    fn decide(&mut self, cx: &Context, session: &str, event: &CoreEvent) -> CoreEvaluation {
        let fresh = Tip::default();
        let reasons = self.tips.get(session).unwrap_or(&fresh).check(&cx.program, event);
        if !reasons.is_empty() {
            return malformed(&cx.program, &cx.registry, reasons);
        }
        let input = CoreInput {
            event: event.clone(),
            history: Vec::new(),
            environment: cx.environment.clone(),
        };
        let lookup = Lookup { backend: self, cx, input: &input, session };
        evaluate_over(&cx.program, &cx.registry, &input, &lookup)
    }

    fn close(&mut self, session: &str) {
        self.tips.remove(session);
        for index in 0..self.plan.relations.len() {
            if let Some(partition) = self.views.get(&(session.to_string(), index as u32)) {
                for row in partition.rows.values() {
                    self.input.push(held(session, index, row.key.as_ref(), &row.event), -1);
                }
            }
        }
        self.commit();
    }
}
