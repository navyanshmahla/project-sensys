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
//!
//! A scan's window is checked before its filter, row by row, and a `BEFORE`
//! anchor can fault. It faults only when the scan has rows, so a keyed
//! lookup is used for such a scan only when the anchor, which must read
//! only the event and the environment, turns out to be a number.

use crate::core_ir::ir::{
    BinaryOpIr, CoreExpr, CoreProgram, FieldMatch, NodeId, Op, PathRoot, Rule, Window,
};
use num_bigint::BigInt;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Relation {
    pub kind: String,
    pub matching: Vec<FieldMatch>,
    /// The row path rows are filed under, when there is one.
    pub path: Option<Vec<String>>,
    pub retention: Retention,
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
    /// A `BEFORE` anchor that must be a number for `probe` to be used.
    pub anchor: Option<CoreExpr>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Plan {
    pub relations: Vec<Relation>,
    /// The scans of each rule, in program order.
    pub rules: Vec<Vec<Use>>,
}

pub(crate) fn compile(program: &CoreProgram) -> Plan {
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
            let (path, probe) = key.unzip();
            let relation = Relation { kind: kind.clone(), matching: matching.clone(), path, retention };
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
            uses.push(Use { node: node.id, relation: index, probe, anchor });
        }
        plan.rules.push(uses);
    }
    plan
}

/// A duration window's width, when it is a valid one.
fn width(nanoseconds: &str) -> Option<BigInt> {
    nanoseconds.parse::<BigInt>().ok().filter(|n| *n >= BigInt::from(0))
}

/// The key of a scan: its row path and the expression it must equal.
fn key(rule: &Rule, scan: NodeId, alias: &str) -> Option<(Vec<String>, CoreExpr)> {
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
    let CoreExpr::Binary { op: BinaryOpIr::Eq, left, right } = first else {
        return None;
    };
    let row = |e: &CoreExpr| match e {
        CoreExpr::Path { root: PathRoot::Alias(a), segments } if a == alias => Some(segments.clone()),
        _ => None,
    };
    match (row(left), row(right)) {
        (Some(path), None) if closed(right) => Some((path, (**right).clone())),
        (None, Some(path)) if closed(left) => Some((path, (**left).clone())),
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
