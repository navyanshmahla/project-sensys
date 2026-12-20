//! What the backend keeps for a program, read off its core IR.
//!
//! Every `Scan` reads a *relation*: the admitted events of one kind whose
//! fields equal the scan's literals. The backend keeps each relation per
//! session, drops rows no scan can see any more, and, where it is safe,
//! files rows under a key so a decision reads only the rows it needs.
//!
//! Nothing here changes what a rule means. A decision still runs the
//! reference evaluator; each scan is only handed fewer rows (`eval::Rows`).
//! A row may be left out only when the evaluator would have dropped it
//! without a fault:
//!
//! - **Outside every window.** A step window is relative to the decided
//!   step, which is past the session's last step. A duration window is
//!   relative to the decided time, which is at most `max_lateness` behind
//!   the newest admitted time.
//! - **A different key.** For `Filter(Scan)` whose predicate starts with
//!   `row.path == expr`, where `expr` reads only the decided event and the
//!   environment: when both sides have values and they differ, the predicate
//!   is plainly false for that row. `AND` stops at a false left side, so
//!   only the first conjunct qualifies. Rows whose path has no value, and
//!   decisions where `expr` has none, fall back to reading every row.
//!   `row.path IN expr` is the same with one lookup per item of `expr`
//!   (the ids in `event.context`): `IN` cannot fault when the row's side
//!   has a value and `expr` is an array, and reads every row when it is
//!   not one.
//!
//! A scan's window is checked before its filter, row by row, and a `BEFORE`
//! anchor can fault. It faults only when the scan has rows, so a keyed
//! lookup is used for such a scan only when the anchor, which must read
//! only the event and the environment, turns out to be a number.

use crate::core_ir::ir::{
    BinaryOpIr, CoreExpr, CoreProgram, FieldMatch, Node, NodeId, Op, PathRoot, Rule, Window,
};
use crate::core_ir::Registry;
use crate::core_ir::value::Exact;
use num_bigint::BigInt;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Relation {
    pub kind: String,
    pub matching: Vec<FieldMatch>,
    /// The row path rows are filed under, when there is one.
    pub path: Option<Vec<String>>,
    pub retention: Retention,
    /// Row paths whose sum is kept per key (`Total`).
    pub sums: Vec<Vec<String>>,
}

/// When a row can be dropped for good.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Retention {
    Forever,
    /// Dead once `step + steps <= last step`.
    Steps(u64),
    /// Dead once `time < newest time - nanoseconds` (the window's width
    /// plus the allowed lateness).
    Nanos(BigInt),
}

impl Retention {
    /// Keeps what either side keeps.
    pub(crate) fn widest(self, other: Self) -> Self {
        match (self, other) {
            (Self::Steps(a), Self::Steps(b)) => Self::Steps(a.max(b)),
            (Self::Nanos(a), Self::Nanos(b)) => Self::Nanos(a.max(b)),
            _ => Self::Forever,
        }
    }
}

/// One scan of a rule.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Use {
    pub node: NodeId,
    pub relation: usize,
    /// The other side of the key equality; `None` reads every row.
    pub probe: Option<CoreExpr>,
    /// The key test is `IN`: `probe` is an array, looked up item by item.
    pub many: bool,
    /// A `BEFORE` anchor that must be a number for `probe` to be used.
    pub anchor: Option<CoreExpr>,
}

/// An `Aggregate` answered from running totals instead of rows:
/// `Aggregate(Filter(Scan))` with no group keys and no window, whose filter
/// is exactly the scan's key equality, so its rows are the rows under one
/// key.
///
/// The totals stand in for the rows only when no row could have faulted.
/// That is checked per decision, on the data: every row of the relation has
/// a key value, and every summed argument under the key is a number.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Total {
    pub node: NodeId,
    /// The scan whose key selects the rows.
    pub scan: NodeId,
    pub calls: Vec<TotalCall>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TotalCall {
    pub slot: u32,
    pub function: String,
    /// Which of the relation's `sums` is the argument; `None` without one.
    pub sum: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Plan {
    pub relations: Vec<Relation>,
    /// The scans of each rule, in program order.
    pub rules: Vec<Vec<Use>>,
    /// The aggregates of each rule that running totals can answer.
    pub totals: Vec<Vec<Total>>,
}

pub(crate) fn compile(program: &CoreProgram, registry: &Registry) -> Plan {
    let lateness = program
        .runtime
        .max_lateness
        .as_deref()
        .and_then(|n| n.parse::<BigInt>().ok())
        .filter(|n| *n >= BigInt::from(0));
    let mut plan = Plan::default();
    for rule in &program.rules {
        let mut uses = Vec::new();
        for node in &rule.nodes {
            let Op::Scan { kind, alias, matching, window } = &node.op else {
                continue;
            };
            let retention = match window {
                None | Some(Window::Before { .. }) => Retention::Forever,
                Some(Window::WithinSteps { steps }) => Retention::Steps(*steps),
                Some(Window::WithinDuration { nanoseconds }) => {
                    match (width(nanoseconds), &lateness) {
                        (Some(width), Some(lateness)) => Retention::Nanos(width + lateness),
                        _ => Retention::Forever,
                    }
                }
            };
            let (keyable, anchor) = match window {
                None | Some(Window::WithinSteps { .. }) => (true, None),
                Some(Window::WithinDuration { nanoseconds }) => (width(nanoseconds).is_some(), None),
                Some(Window::Before { anchor }) => (closed(anchor), Some(anchor.clone())),
            };
            let key = if keyable { key(rule, node.id, alias) } else { None };
            let anchor = anchor.filter(|_| key.is_some());
            let many = key.as_ref().is_some_and(|key| key.2);
            let (path, probe) = key.map(|(path, probe, _)| (path, probe)).unzip();
            let relation =
                Relation { kind: kind.clone(), matching: matching.clone(), path, retention, sums: Vec::new() };
            let same = |r: &Relation| {
                (&r.kind, &r.matching, &r.path) == (&relation.kind, &relation.matching, &relation.path)
            };
            let index = match plan.relations.iter().position(same) {
                Some(index) => {
                    let kept = &mut plan.relations[index].retention;
                    *kept = kept.clone().widest(relation.retention);
                    index
                }
                None => {
                    plan.relations.push(relation);
                    plan.relations.len() - 1
                }
            };
            uses.push(Use { node: node.id, relation: index, probe, many, anchor });
        }
        let totals = rule.nodes.iter().filter_map(|n| total(rule, n, &uses, &mut plan.relations, registry));
        plan.totals.push(totals.collect());
        plan.rules.push(uses);
    }
    plan
}

/// The running totals that answer `node`, when it has the shape of `Total`.
fn total(
    rule: &Rule,
    node: &Node,
    uses: &[Use],
    relations: &mut [Relation],
    registry: &Registry,
) -> Option<Total> {
    let Op::Aggregate { input, keys, aggregates } = &node.op else {
        return None;
    };
    let op = |id: NodeId| rule.nodes.iter().find(|n| n.id == id).map(|n| &n.op);
    let Op::Filter { input: scan, predicate } = op(*input)? else {
        return None;
    };
    let Op::Scan { alias, window: None, .. } = op(*scan)? else {
        return None;
    };
    let scanned = uses.iter().find(|u| u.node == *scan)?;
    let lone = |id: NodeId| rule.nodes.iter().filter(|n| n.op.inputs().contains(&id)).count() == 1;
    // One key, so the rows under it are exactly the aggregate's rows.
    let keyed = scanned.probe.is_some()
        && !scanned.many
        && !matches!(predicate, CoreExpr::Binary { op: BinaryOpIr::And, .. });
    if !keys.is_empty() || !keyed || !lone(*input) {
        return None;
    }
    let sums = &mut relations[scanned.relation].sums;
    let mut calls = Vec::new();
    for call in aggregates {
        let function = registry.aggregate(&call.function)?;
        let sum = match &call.argument {
            None => None,
            Some(CoreExpr::Path { root: PathRoot::Alias(a), segments }) if a == alias => {
                Some(sums.iter().position(|p| p == segments).unwrap_or_else(|| {
                    sums.push(segments.clone());
                    sums.len() - 1
                }))
            }
            Some(_) => return None,
        };
        // Whether the function can be answered from totals at all.
        function.given_totals(0, sum.map(|_| Exact::integer(0)).as_ref())?;
        calls.push(TotalCall { slot: call.slot, function: call.function.clone(), sum });
    }
    Some(Total { node: node.id, scan: *scan, calls })
}

/// A duration window's width, when it is a valid one.
fn width(nanoseconds: &str) -> Option<BigInt> {
    nanoseconds.parse::<BigInt>().ok().filter(|n| *n >= BigInt::from(0))
}

/// The key of a scan: its row path, the expression it is tested against,
/// and whether the test is `IN` (true) or `==`.
fn key(rule: &Rule, scan: NodeId, alias: &str) -> Option<(Vec<String>, CoreExpr, bool)> {
    let mut readers = rule.nodes.iter().filter(|n| n.op.inputs().contains(&scan));
    let (Some(reader), None) = (readers.next(), readers.next()) else {
        return None;
    };
    let Op::Filter { predicate, .. } = &reader.op else {
        return None;
    };
    let mut first = predicate;
    while let CoreExpr::Binary { op: BinaryOpIr::And, left, .. } = first {
        first = left;
    }
    let row = |e: &CoreExpr| match e {
        CoreExpr::Path { root: PathRoot::Alias(a), segments } if a == alias => Some(segments.clone()),
        _ => None,
    };
    match first {
        CoreExpr::Binary { op: BinaryOpIr::Eq, left, right } => match (row(left), row(right)) {
            (Some(path), None) if closed(right) => Some((path, (**right).clone(), false)),
            (None, Some(path)) if closed(left) => Some((path, (**left).clone(), false)),
            _ => None,
        },
        // The row is the item, the closed side the collection.
        CoreExpr::Binary { op: BinaryOpIr::In, left, right } if closed(right) => {
            Some((row(left)?, (**right).clone(), true))
        }
        _ => None,
    }
}

/// Whether an expression reads only the decided event and the environment.
fn closed(expr: &CoreExpr) -> bool {
    let mut closed = true;
    expr.walk(&mut |e| match e {
        CoreExpr::Path { root: PathRoot::Event | PathRoot::Environment, .. } => {}
        CoreExpr::Path { .. } | CoreExpr::GroupKey { .. } | CoreExpr::AggregateValue { .. } => {
            closed = false;
        }
        _ => {}
    });
    closed
}

/// A plain-text report of the plan: per policy and per `LET`, the rows it
/// reads, how they are found and how long they are kept.
pub(crate) fn explain(program: &CoreProgram, registry: &Registry) -> String {
    use std::fmt::Write;
    let plan = compile(program, registry);
    let mut out = String::new();
    for ((rule, uses), totals) in program.rules.iter().zip(&plan.rules).zip(&plan.totals) {
        writeln!(out, "{}", rule.id).unwrap();
        if rule.lets.is_empty() {
            writeln!(out, "  reads no history").unwrap();
        }
        for binding in &rule.lets {
            // The operators this let is made of.
            let mut nodes = vec![binding.root];
            let mut next = 0;
            while let Some(id) = nodes.get(next).copied() {
                next += 1;
                if let Some(node) = rule.nodes.iter().find(|n| n.id == id) {
                    nodes.extend(node.op.inputs());
                }
            }
            writeln!(out, "  {}", binding.name).unwrap();
            for scan in uses.iter().filter(|scan| nodes.contains(&scan.node)) {
                let relation = &plan.relations[scan.relation];
                let fields: Vec<String> = relation
                    .matching
                    .iter()
                    .map(|m| match &m.value {
                        crate::core_ir::ir::LiteralIr::String(text) => text.clone(),
                        other => format!("{other:?}"),
                    })
                    .collect();
                let found = match (&relation.path, &scan.probe) {
                    (Some(path), Some(_)) if scan.many => {
                        format!("looked up by {}, once per item of the list it is tested against", path.join("."))
                    }
                    (Some(path), Some(_)) => format!("looked up by {}", path.join(".")),
                    _ => "every row is read".to_string(),
                };
                let kept = match &relation.retention {
                    Retention::Forever => "kept until the session closes".to_string(),
                    Retention::Steps(steps) => format!("kept for {steps} steps"),
                    Retention::Nanos(nanos) => format!("kept for {} behind the newest time", duration(nanos)),
                };
                writeln!(out, "    {} {}: {found}; {kept}", fields.join(" "), relation.kind).unwrap();
            }
            for total in totals.iter().filter(|total| nodes.contains(&total.node)) {
                let calls: Vec<&str> = total.calls.iter().map(|call| call.function.as_str()).collect();
                writeln!(out, "    answered from running totals ({}) when no row can fault", calls.join(", ")).unwrap();
            }
        }
    }
    out
}

/// Nanoseconds as `1d 2h 3m 4s`, or as nanoseconds when not whole seconds.
fn duration(nanos: &BigInt) -> String {
    let second = BigInt::from(1_000_000_000u64);
    let whole = nanos / &second;
    let Ok(mut seconds) = u64::try_from(&whole) else {
        return format!("{nanos}ns");
    };
    if &whole * &second != *nanos || seconds == 0 {
        return format!("{nanos}ns");
    }
    let mut parts = Vec::new();
    for (unit, size) in [("d", 86_400), ("h", 3_600), ("m", 60), ("s", 1)] {
        if seconds >= size {
            parts.push(format!("{}{unit}", seconds / size));
            seconds %= size;
        }
    }
    parts.join(" ")
}
