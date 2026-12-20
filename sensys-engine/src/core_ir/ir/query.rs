//! Queries: a per-rule arena of relational operators over the event log.

use super::expr::CoreExpr;
use crate::core_ir::ir::{LiteralIr, OrderDirectionIr};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct NodeId(pub u32);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Node {
    pub id: NodeId,
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Op {
    /// History events of one kind whose fields equal the given literals,
    /// optionally restricted to a window relative to the decided event.
    Scan {
        kind: String,
        alias: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        matching: Vec<FieldMatch>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<Window>,
    },
    /// The rows of an earlier array-valued `Let`, with their positions.
    LetRef {
        name: String,
        alias: String,
    },
    Filter {
        input: NodeId,
        predicate: CoreExpr,
    },
    Join {
        left: NodeId,
        right: NodeId,
        predicate: CoreExpr,
    },
    Aggregate {
        input: NodeId,
        keys: Vec<GroupKey>,
        aggregates: Vec<AggregateCall>,
    },
    Sort {
        input: NodeId,
        keys: Vec<SortKey>,
    },
    Limit {
        input: NodeId,
        count: u64,
    },
    /// Evaluate every key of every row, keep the first `count` in order.
    TopK {
        input: NodeId,
        keys: Vec<SortKey>,
        count: u64,
    },
    Project {
        input: NodeId,
        expr: CoreExpr,
    },
    Distinct {
        input: NodeId,
    },
    Materialize {
        input: NodeId,
        mode: Cardinality,
    },
}

/// Equality on a field, checked before anything else; never faults.
/// A missing field or a non-record on the way does not match.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct FieldMatch {
    pub path: Vec<String>,
    pub value: LiteralIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "window", rename_all = "snake_case")]
pub(crate) enum Window {
    /// Steps strictly before `anchor`.
    Before { anchor: CoreExpr },
    /// Earlier steps no more than `steps` before the decided event.
    WithinSteps { steps: u64 },
    /// Earlier steps whose time is within `nanoseconds` before the decided event.
    WithinDuration { nanoseconds: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct GroupKey {
    pub slot: u32,
    pub expr: CoreExpr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct AggregateCall {
    pub slot: u32,
    /// A registered aggregate (`ext::AggregateFn`), by name.
    pub function: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument: Option<CoreExpr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct SortKey {
    pub key: SortKeyKind,
    pub direction: OrderDirectionIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "key", rename_all = "snake_case")]
pub(crate) enum SortKeyKind {
    Expr {
        expr: CoreExpr,
    },
    /// The step of the event bound to `alias`.
    EventStep {
        alias: String,
    },
    /// The id of the event bound to `alias`.
    EventId {
        alias: String,
    },
    /// The position of a `LetRef` row in its let's array.
    Position {
        alias: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cardinality {
    /// Exactly the one value; none is MISSING, more than one is ERROR.
    Scalar,
    /// At most one value; none is MISSING, more than one is ERROR.
    OptionalSingle,
    Array,
}

impl Op {
    /// Nodes this operator reads.
    pub(crate) fn inputs(&self) -> Vec<NodeId> {
        match self {
            Self::Scan { .. } | Self::LetRef { .. } => Vec::new(),
            Self::Join { left, right, .. } => vec![*left, *right],
            Self::Filter { input, .. }
            | Self::Aggregate { input, .. }
            | Self::Sort { input, .. }
            | Self::Limit { input, .. }
            | Self::TopK { input, .. }
            | Self::Project { input, .. }
            | Self::Distinct { input }
            | Self::Materialize { input, .. } => vec![*input],
        }
    }

    /// Expressions this operator evaluates.
    pub(crate) fn exprs(&self) -> Vec<&CoreExpr> {
        match self {
            Self::Scan {
                window: Some(Window::Before { anchor }),
                ..
            } => vec![anchor],
            Self::Scan { .. }
            | Self::LetRef { .. }
            | Self::Limit { .. }
            | Self::Distinct { .. }
            | Self::Materialize { .. } => Vec::new(),
            Self::Filter { predicate, .. } | Self::Join { predicate, .. } => vec![predicate],
            Self::Project { expr, .. } => vec![expr],
            Self::Aggregate {
                keys, aggregates, ..
            } => keys
                .iter()
                .map(|k| &k.expr)
                .chain(aggregates.iter().filter_map(|a| a.argument.as_ref()))
                .collect(),
            Self::Sort { keys, .. } | Self::TopK { keys, .. } => sort_exprs(keys),
        }
    }
}

fn sort_exprs(keys: &[SortKey]) -> Vec<&CoreExpr> {
    keys.iter()
        .filter_map(|k| match &k.key {
            SortKeyKind::Expr { expr } => Some(expr),
            _ => None,
        })
        .collect()
}
