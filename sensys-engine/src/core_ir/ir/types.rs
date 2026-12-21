//! Shared value types: schemas, literals, operators and decisions.
use super::CoreExpr;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactNumberIr {
    pub numerator: String,
    pub denominator: String,
}

#[allow(private_interfaces)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldSchemaIr {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: TypeIr,
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// A constant; front ends check it, the engine never reads it.
    pub default: Option<CoreExpr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TypeIr {
    String,
    Number,
    Boolean,
    Timestamp,
    Duration,
    Null,
    Any,
    Optional { inner: Box<TypeIr> },
    Array { items: Box<TypeIr> },
    Object { fields: Vec<FieldSchemaIr> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionIr {
    Allow,
    Warn,
    RequireHumanApproval,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderDirectionIr {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum LiteralIr {
    String(String),
    Number(ExactNumberIr),
    Duration { nanoseconds: String },
    Boolean(bool),
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnaryOpIr {
    Not,
    Negate,
    Positive,
    Exists,
    NotExists,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BinaryOpIr {
    Add,
    Subtract,
    Multiply,
    Divide,
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
    And,
    Or,
    In,
    NotIn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionQuantifierIr {
    All,
    Any,
    None,
}
