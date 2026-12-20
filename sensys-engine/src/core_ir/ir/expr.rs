//! Expressions: the fixed scalar language.
//!
//! The operators are the language core and change rarely. New behaviour is
//! added as a named function through `Call`, never as a new variant.

use crate::core_ir::ir::{BinaryOpIr, CollectionQuantifierIr, LiteralIr, UnaryOpIr};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum CoreExpr {
    Literal {
        value: LiteralIr,
    },
    Path {
        root: PathRoot,
        segments: Vec<String>,
    },
    Array {
        items: Vec<CoreExpr>,
    },
    Record {
        fields: Vec<RecordField>,
    },
    Unary {
        op: UnaryOpIr,
        expr: Box<CoreExpr>,
    },
    Binary {
        op: BinaryOpIr,
        left: Box<CoreExpr>,
        right: Box<CoreExpr>,
    },
    Quantifier {
        quantifier: CollectionQuantifierIr,
        variable: String,
        collection: Box<CoreExpr>,
        predicate: Box<CoreExpr>,
    },
    /// A registered scalar function (`ext::ScalarFn`), by name.
    Call {
        function: String,
        args: Vec<CoreExpr>,
    },
    /// A group key produced by the nearest `Aggregate` below.
    GroupKey {
        slot: u32,
    },
    /// An aggregate result produced by the nearest `Aggregate` below.
    AggregateValue {
        slot: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "root", content = "name", rename_all = "snake_case")]
pub(crate) enum PathRoot {
    /// The event being decided.
    Event,
    Environment,
    /// A row alias bound by `Scan` or `LetRef`.
    Alias(String),
    /// A named query result (`Let`) of the same rule.
    Let(String),
    /// A quantifier variable.
    Variable(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct RecordField {
    pub name: String,
    pub value: CoreExpr,
}

impl CoreExpr {
    /// Every expression directly below this one.
    pub(crate) fn children(&self) -> Vec<&CoreExpr> {
        match self {
            Self::Literal { .. }
            | Self::Path { .. }
            | Self::GroupKey { .. }
            | Self::AggregateValue { .. } => Vec::new(),
            Self::Array { items } | Self::Call { args: items, .. } => items.iter().collect(),
            Self::Record { fields } => fields.iter().map(|f| &f.value).collect(),
            Self::Unary { expr, .. } => vec![expr],
            Self::Binary { left, right, .. } => vec![left, right],
            Self::Quantifier {
                collection,
                predicate,
                ..
            } => vec![collection, predicate],
        }
    }

    /// Visit this expression and every expression below it.
    pub(crate) fn walk<'a>(&'a self, f: &mut impl FnMut(&'a CoreExpr)) {
        f(self);
        for child in self.children() {
            child.walk(f);
        }
    }
}
