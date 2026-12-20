//! Reference semantics of the core IR.
//!
//! Evaluation is lazy: only demanded values are computed, and only demanded
//! values can produce MISSING or ERROR. Each decision starts with empty let
//! caches. `let EXISTS` runs only the row-determining operators. Outputs are
//! combined through the registry; no output kind is known here.
//!
//! Inputs are already decoded and validated; the program is assumed valid
//! (`validate`). Faults for malformed programs exist only so that evaluation
//! never panics.

pub(crate) mod admit;
mod expr;
mod query;

use super::error;
use super::ext::Registry;
use super::ir::*;
use crate::core_ir::value::literal;
use crate::core_ir::value::{EvalResult, Fault, Outcome, Value};
use num_bigint::BigInt;
use std::collections::{BTreeMap, BTreeSet};

/// One entry of the event log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoreEvent {
    pub kind: String,
    pub step: u64,
    /// Nanoseconds.
    pub time: BigInt,
    /// Unique and stable; the last tie-breaker.
    pub id: String,
    /// What paths see. Engine fields above are not copied into it.
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoreInput {
    /// The event being decided.
    pub event: CoreEvent,
    /// Earlier events, in log order.
    pub history: Vec<CoreEvent>,
    pub environment: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RuleEvaluation {
    pub rule_id: String,
    pub outcome: Outcome,
    /// The case value, sent to `emit`; `None` when not applicable.
    pub emitted: Option<Value>,
    pub fault: Option<Fault>,
    pub let_values: BTreeMap<String, EvalResult<Value>>,
    /// Lets only ever asked `EXISTS`; their values were never computed.
    pub let_presence: BTreeMap<String, EvalResult<bool>>,
    pub let_evaluations: BTreeMap<String, usize>,
    /// The check that failed or faulted, by position. `None` when the rule
    /// passed, did not apply, or faulted in its trigger.
    pub failed: Option<usize>,
    /// For each let that was evaluated and found event rows: the first few,
    /// in the order the let has them. Says what a failing rule found;
    /// never affects a result.
    pub found: BTreeMap<String, Vec<Found>>,
    /// The value that was missing, as a path (`event.context`), when the
    /// outcome is `Missing` and a path is what was missing.
    pub missing: Option<String>,
    /// The history row being read when the rule faulted, when the fault is
    /// about that row: the item an answer or a field is missing on.
    pub at: Vec<Found>,
}

/// A history event a let found.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Found {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// How many found events are kept per let.
const FOUND_LIMIT: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoreEvaluation {
    /// Rule order, including rules that do not apply.
    pub rules: Vec<RuleEvaluation>,
    /// Combined value of every declared output.
    pub outputs: BTreeMap<String, Value>,
    /// Why the decided event was malformed; empty when rules ran (`admit`).
    pub malformed: Vec<admit::Malformed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LetEvaluation {
    pub value: EvalResult<Value>,
    pub let_values: BTreeMap<String, EvalResult<Value>>,
    pub let_presence: BTreeMap<String, EvalResult<bool>>,
    pub let_evaluations: BTreeMap<String, usize>,
}

/// Where scans get their rows when they do not read `CoreInput::history`.
///
/// `scan` returns, in log order, the history rows the scan `node` of rule
/// `rule` (its position in the program) may need. It may leave out a row
/// only when the scan, or a filter directly on it, would have dropped that
/// row without a fault. Rows the scan does not match are ignored.
pub(crate) trait Rows {
    fn scan(&self, rule: usize, node: NodeId) -> Vec<&CoreEvent>;

    /// The result of the `Aggregate` operator `node`, by slot, when the
    /// source already knows it. Only for an aggregate without group keys,
    /// and only when computing it from the rows would give this without a
    /// fault. `None` computes it from the rows.
    fn aggregate(&self, _rule: usize, _node: NodeId) -> Option<BTreeMap<u32, Value>> {
        None
    }
}

pub(crate) fn evaluate(
    program: &CoreProgram,
    registry: &Registry,
    input: &CoreInput,
) -> CoreEvaluation {
    evaluate_rows(program, registry, input, None)
}

/// `evaluate`, with every scan reading from `rows` instead of
/// `input.history`.
pub(crate) fn evaluate_over(
    program: &CoreProgram,
    registry: &Registry,
    input: &CoreInput,
    rows: &dyn Rows,
) -> CoreEvaluation {
    evaluate_rows(program, registry, input, Some(rows))
}

fn evaluate_rows(
    program: &CoreProgram,
    registry: &Registry,
    input: &CoreInput,
    rows: Option<&dyn Rows>,
) -> CoreEvaluation {
    let mut rules = Vec::with_capacity(program.rules.len());
    for (index, rule) in program.rules.iter().enumerate() {
        let mut executor = Executor::new(rule, registry, input);
        executor.rows = rows.map(|rows| (index, rows));
        let (outcome, fault) = match executor.outcome() {
            Ok(outcome) => (outcome, None),
            Err(Fault::Missing) => (Outcome::Missing, Some(Fault::Missing)),
            Err(fault) => (Outcome::Error, Some(fault)),
        };
        let case = match outcome {
            Outcome::NotApplicable => None,
            Outcome::Pass => Some(&rule.case.pass),
            Outcome::Fail => Some(&rule.case.fail),
            Outcome::Missing => Some(&rule.case.missing),
            Outcome::Error => Some(&rule.case.error),
        };
        // What the fault is about. Neither changes a result.
        let missed = executor.missed.take().filter(|_| fault == Some(Fault::Missing));
        let on_row = match (&fault, &missed) {
            (Some(Fault::Missing), missed) => missed.as_ref().is_some_and(|(_, row)| *row),
            (Some(Fault::Error(_)), _) => true,
            (None, _) => false,
        };
        rules.push(RuleEvaluation {
            rule_id: rule.id.clone(),
            outcome,
            emitted: case.map(|v| literal(v).unwrap_or(Value::Missing)),
            fault,
            let_values: executor.lets,
            let_presence: executor.presence,
            let_evaluations: executor.counts,
            failed: executor.failed,
            found: executor.found,
            missing: missed.map(|(path, _)| path),
            at: if on_row { executor.at } else { Vec::new() },
        });
    }
    let mut outputs = BTreeMap::new();
    for output in &program.outputs {
        let default = literal(output.default_for(&input.event.kind)).unwrap_or(Value::Missing);
        let emitted: Vec<Value> = program
            .rules
            .iter()
            .zip(&rules)
            .filter(|(rule, _)| rule.emit == output.name)
            .filter_map(|(_, result)| result.emitted.clone())
            .collect();
        let value = match registry.output(&output.kind) {
            Some(kind) => kind.combine(&emitted, &default),
            None => Value::Missing,
        };
        outputs.insert(output.name.clone(), value);
    }
    CoreEvaluation {
        rules,
        outputs,
        malformed: Vec::new(),
    }
}

/// A history event that was not admitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rejected {
    /// Its position in the history.
    pub index: usize,
    pub reasons: Vec<admit::Malformed>,
}

/// One decision with admission: the history must be an admitted log, and a
/// decided event that cannot follow it is malformed (see `admit`).
pub(crate) fn decide(
    program: &CoreProgram,
    registry: &Registry,
    input: &CoreInput,
) -> Result<CoreEvaluation, Rejected> {
    let tip = admit::Tip::of(program, &input.history)
        .map_err(|(index, reasons)| Rejected { index, reasons })?;
    let reasons = tip.check(program, &input.event);
    Ok(if reasons.is_empty() {
        evaluate(program, registry, input)
    } else {
        admit::malformed(program, registry, reasons)
    })
}

/// Force one let and its dependencies without evaluating the trigger or the
/// checks. Uses fresh caches, like a new decision.
pub(crate) fn evaluate_let(
    rule: &Rule,
    registry: &Registry,
    input: &CoreInput,
    name: &str,
) -> LetEvaluation {
    let mut executor = Executor::new(rule, registry, input);
    let value = executor.let_value(name);
    LetEvaluation {
        value,
        let_values: executor.lets,
        let_presence: executor.presence,
        let_evaluations: executor.counts,
    }
}

/// Evaluate an expression that reads only the decided event and the
/// environment (no row, let or variable).
pub(crate) fn evaluate_closed(
    rule: &Rule,
    registry: &Registry,
    input: &CoreInput,
    expr: &CoreExpr,
) -> EvalResult<Value> {
    Executor::new(rule, registry, input).eval(expr, &Frame::default())
}

struct Executor<'a> {
    rule: &'a Rule,
    registry: &'a Registry,
    input: &'a CoreInput,
    /// The rule's position and the source of its scans' rows, when that is
    /// not `input.history`.
    rows: Option<(usize, &'a dyn Rows)>,
    nodes: BTreeMap<NodeId, &'a Op>,
    lets: BTreeMap<String, EvalResult<Value>>,
    presence: BTreeMap<String, EvalResult<bool>>,
    counts: BTreeMap<String, usize>,
    active_lets: BTreeSet<String>,
    active_nodes: BTreeSet<NodeId>,
    /// The lets being evaluated, innermost last.
    let_stack: Vec<String>,
    failed: Option<usize>,
    found: BTreeMap<String, Vec<Found>>,
    at: Vec<Found>,
    /// The last path that had no value, and whether it reads a history row.
    missed: Option<(String, bool)>,
}

impl<'a> Executor<'a> {
    fn new(rule: &'a Rule, registry: &'a Registry, input: &'a CoreInput) -> Self {
        Self {
            rule,
            registry,
            input,
            rows: None,
            nodes: rule.nodes.iter().map(|n| (n.id, &n.op)).collect(),
            lets: BTreeMap::new(),
            presence: BTreeMap::new(),
            counts: BTreeMap::new(),
            active_lets: BTreeSet::new(),
            active_nodes: BTreeSet::new(),
            let_stack: Vec::new(),
            failed: None,
            found: BTreeMap::new(),
            at: Vec::new(),
            missed: None,
        }
    }

    fn declared(&self, name: &str) -> EvalResult<&'a Let> {
        self.rule
            .lets
            .iter()
            .find(|l| l.name == name)
            .ok_or_else(|| error("unknown let"))
    }

    fn let_value(&mut self, name: &str) -> EvalResult<Value> {
        if let Some(cached) = self.lets.get(name) {
            return cached.clone();
        }
        if !self.active_lets.insert(name.into()) {
            return Err(error("cyclic binding"));
        }
        *self.counts.entry(name.into()).or_default() += 1;
        self.let_stack.push(name.into());
        let result = self
            .declared(name)
            .and_then(|l| self.node(l.root))
            .and_then(Data::value);
        self.let_stack.pop();
        self.active_lets.remove(name);
        self.lets.insert(name.into(), result.clone());
        result
    }

    /// `let EXISTS`. A scalar let has no rows for its consumer: it is
    /// evaluated fully. Otherwise only the row-determining operators run.
    fn let_exists(&mut self, name: &str) -> EvalResult<bool> {
        if let Some(presence) = self.presence.get(name) {
            return presence.clone();
        }
        let root = self.declared(name).ok().map(|l| l.root);
        let scalar = root.and_then(|r| self.nodes.get(&r)).is_some_and(|op| {
            matches!(
                op,
                Op::Materialize {
                    mode: Cardinality::Scalar,
                    ..
                }
            )
        });
        if scalar {
            let result = self.let_value(name).map(|v| present(&v));
            self.presence.insert(name.into(), result.clone());
            return result;
        }
        if !self.active_lets.insert(name.into()) {
            return Err(error("cyclic binding"));
        }
        *self.counts.entry(name.into()).or_default() += 1;
        self.let_stack.push(name.into());
        let result = match root {
            Some(root) => self.nonempty(name, root),
            None => Err(error("unknown let")),
        };
        self.let_stack.pop();
        self.active_lets.remove(name);
        self.presence.insert(name.into(), result.clone());
        result
    }

    fn outcome(&mut self) -> EvalResult<Outcome> {
        let trigger = &self.rule.trigger;
        if self.input.event.kind != trigger.kind
            || !matches_all(&self.input.event.value, &trigger.matching)
        {
            return Ok(Outcome::NotApplicable);
        }
        let empty = Frame::default();
        for filter in &trigger.filters {
            if !self.eval(filter, &empty)?.boolean()? {
                return Ok(Outcome::NotApplicable);
            }
        }
        for (index, check) in self.rule.check.iter().enumerate() {
            self.failed = Some(index);
            if !self.eval(check, &empty)?.boolean()? {
                return Ok(Outcome::Fail);
            }
        }
        self.failed = None;
        Ok(Outcome::Pass)
    }

    /// Remembers the events in `rows` as what the let being evaluated found.
    fn note_found(&mut self, rows: &[Frame]) {
        let Some(name) = self.let_stack.last() else { return };
        let mut found: Vec<Found> = rows.iter().flat_map(Frame::found).collect();
        found.truncate(FOUND_LIMIT);
        if !found.is_empty() {
            self.found.insert(name.clone(), found);
        }
    }
}

impl Frame {
    /// The history events this row is made of.
    fn found(&self) -> impl Iterator<Item = Found> + '_ {
        self.events.iter().map(|(alias, (_, id))| {
            let tool = match self.aliases.get(alias) {
                Some(Value::Record(fields)) => match fields.get("tool") {
                    Some(Value::String(tool)) => Some(tool.clone()),
                    _ => None,
                },
                _ => None,
            };
            Found { id: id.clone(), kind: self.kinds.get(alias).cloned().unwrap_or_default(), tool }
        })
    }
}

/// One row while a query runs.
#[derive(Clone, Default)]
struct Frame {
    aliases: BTreeMap<String, Value>,
    /// Step and id of event rows, by alias.
    events: BTreeMap<String, (u64, String)>,
    /// Kind of event rows, by alias.
    kinds: BTreeMap<String, String>,
    /// Positions of let rows, by alias.
    positions: BTreeMap<String, usize>,
    groups: BTreeMap<u32, Value>,
    aggregates: BTreeMap<u32, Value>,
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
            Self::Value(_) => Err(error("expected row relation")),
        }
    }

    fn value(self) -> EvalResult<Value> {
        match self {
            Self::Value(value) => Ok(value),
            Self::Rows(_) => Err(error("binding is not materialized")),
        }
    }
}

/// `EXISTS` on arrays means non-empty; on scalars, present (`null` is present).
fn present(value: &Value) -> bool {
    match value {
        Value::Missing => false,
        Value::Array(items) => !items.is_empty(),
        _ => true,
    }
}

pub(crate) fn matches_all(value: &Value, matching: &[FieldMatch]) -> bool {
    matching
        .iter()
        .all(|m| match (value.clone().path(&m.path), literal(&m.value)) {
            (Ok(found), Ok(wanted)) => found == wanted,
            _ => false,
        })
}
