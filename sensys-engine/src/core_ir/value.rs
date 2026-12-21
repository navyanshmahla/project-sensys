//! Values, exact numbers and the scalar operators: what every evaluator and
//! backend computes with.

use super::error;
use crate::core_ir::ir::{BinaryOpIr, LiteralIr, UnaryOpIr};
use crate::logical_plan::ir::{AggregateIr};
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed, Zero};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// Why a value could not be computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fault {
    Missing,
    Error(String),
}

pub(crate) type EvalResult<T> = Result<T, Fault>;

/// What a rule came to for one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    NotApplicable,
    Pass,
    Fail,
    Missing,
    Error,
}

/// Canonical arbitrary-precision rational. No float conversion is provided.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Exact {
    numerator: BigInt,
    denominator: BigInt,
}

impl Exact {
    pub fn new(numerator: impl Into<BigInt>, denominator: impl Into<BigInt>) -> EvalResult<Self> {
        let (mut n, mut d) = (numerator.into(), denominator.into());
        if d.is_zero() {
            return Err(error("division by zero"));
        }
        if d.is_negative() {
            n = -n;
            d = -d;
        }
        let gcd = n.gcd(&d);
        Ok(Self {
            numerator: n / &gcd,
            denominator: d / gcd,
        })
    }

    pub fn integer(value: impl Into<BigInt>) -> Self {
        Self {
            numerator: value.into(),
            denominator: BigInt::one(),
        }
    }

    pub fn parse(numerator: &str, denominator: &str) -> EvalResult<Self> {
        Self::new(integer(numerator)?, integer(denominator)?)
    }

    pub fn numerator(&self) -> &BigInt {
        &self.numerator
    }
    pub fn denominator(&self) -> &BigInt {
        &self.denominator
    }

    pub(crate) fn add(&self, rhs: &Self) -> Self {
        Self::new(
            &self.numerator * &rhs.denominator + &rhs.numerator * &self.denominator,
            &self.denominator * &rhs.denominator,
        )
        .unwrap()
    }

    pub(crate) fn negate(&self) -> Self {
        Self {
            numerator: -&self.numerator,
            denominator: self.denominator.clone(),
        }
    }

    fn multiply(&self, rhs: &Self) -> Self {
        Self::new(
            &self.numerator * &rhs.numerator,
            &self.denominator * &rhs.denominator,
        )
        .unwrap()
    }

    fn divide(&self, rhs: &Self) -> EvalResult<Self> {
        Self::new(
            &self.numerator * &rhs.denominator,
            &self.denominator * &rhs.numerator,
        )
    }
}

impl Ord for Exact {
    fn cmp(&self, other: &Self) -> Ordering {
        (&self.numerator * &other.denominator).cmp(&(&other.numerator * &self.denominator))
    }
}
impl PartialOrd for Exact {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Missing is an absent optional value, not an evaluation fault. Requiring it
/// as an operand raises Fault::Missing; EXISTS may inspect it safely.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Value {
    Missing,
    Null,
    Boolean(bool),
    Number(Exact),
    String(String),
    Timestamp(BigInt),
    Duration(BigInt),
    Array(Vec<Value>),
    Record(BTreeMap<String, Value>),
}

impl Value {
    pub fn number(value: impl Into<BigInt>) -> Self {
        Self::Number(Exact::integer(value))
    }

    pub fn rational(n: &str, d: &str) -> EvalResult<Self> {
        Exact::parse(n, d).map(Self::Number)
    }

    pub fn record<const N: usize>(fields: [(&str, Value); N]) -> Self {
        Self::Record(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    pub(crate) fn required(&self) -> EvalResult<&Self> {
        if *self == Self::Missing {
            Err(Fault::Missing)
        } else {
            Ok(self)
        }
    }

    pub(crate) fn boolean(&self) -> EvalResult<bool> {
        match self.required()? {
            Self::Boolean(value) => Ok(*value),
            _ => Err(error("expected boolean")),
        }
    }

    pub(crate) fn array(self) -> EvalResult<Vec<Self>> {
        self.required()?;
        match self {
            Self::Array(values) => Ok(values),
            _ => Err(error("expected array")),
        }
    }

    pub(crate) fn path(mut self, segments: &[String]) -> EvalResult<Self> {
        for segment in segments {
            self = match self {
                Self::Record(mut fields) => fields.remove(segment).unwrap_or(Self::Missing),
                Self::Missing => Self::Missing,
                _ => return Err(error("path through non-record")),
            };
        }
        Ok(self)
    }
}

pub(crate) fn integer(value: &str) -> EvalResult<BigInt> {
    value.parse().map_err(|_| error("invalid integer"))
}

pub(crate) fn literal(value: &LiteralIr) -> EvalResult<Value> {
    Ok(match value {
        LiteralIr::String(s) => Value::String(s.clone()),
        LiteralIr::Number(n) => Value::Number(Exact::parse(&n.numerator, &n.denominator)?),
        LiteralIr::Duration { nanoseconds } => Value::Duration(integer(nanoseconds)?),
        LiteralIr::Boolean(b) => Value::Boolean(*b),
        LiteralIr::Null => Value::Null,
    })
}

pub(crate) fn unary(op: UnaryOpIr, value: Value) -> EvalResult<Value> {
    use UnaryOpIr::*;
    if matches!(op, Exists | NotExists) {
        let exists = match &value {
            Value::Missing => false,
            Value::Array(items) => !items.is_empty(),
            _ => true,
        };
        return Ok(Value::Boolean(if op == Exists { exists } else { !exists }));
    }
    value.required()?;
    match (op, value) {
        (Not, Value::Boolean(b)) => Ok(Value::Boolean(!b)),
        (Negate, Value::Number(n)) => Ok(Value::Number(n.negate())),
        (Positive, n @ Value::Number(_)) => Ok(n),
        _ => Err(error("invalid unary operands")),
    }
}

pub(crate) fn binary(op: BinaryOpIr, left: Value, right: Value) -> EvalResult<Value> {
    use BinaryOpIr::*;
    use Value::*;
    left.required()?;
    right.required()?;
    if matches!(op, Eq | Neq) {
        return Ok(Boolean(if op == Eq {
            left == right
        } else {
            left != right
        }));
    }
    if matches!(op, In | NotIn) {
        let found = right.array()?.contains(&left);
        return Ok(Boolean(if op == In { found } else { !found }));
    }
    if matches!(op, Gt | Gte | Lt | Lte) {
        let ordering = match (&left, &right) {
            (Number(a), Number(b)) => a.cmp(b),
            (String(a), String(b)) => a.cmp(b),
            (Timestamp(a), Timestamp(b)) | (Duration(a), Duration(b)) => a.cmp(b),
            _ => return Err(error("invalid ordered operands")),
        };
        return Ok(Boolean(match op {
            Gt => ordering.is_gt(),
            Gte => !ordering.is_lt(),
            Lt => ordering.is_lt(),
            Lte => !ordering.is_gt(),
            _ => unreachable!(),
        }));
    }
    match (op, left, right) {
        (Add, Number(a), Number(b)) => Ok(Number(a.add(&b))),
        (Subtract, Number(a), Number(b)) => Ok(Number(a.add(&b.negate()))),
        (Multiply, Number(a), Number(b)) => Ok(Number(a.multiply(&b))),
        (Divide, Number(a), Number(b)) => a.divide(&b).map(Number),
        (Add, Timestamp(a), Duration(b)) | (Add, Duration(a), Timestamp(b)) => Ok(Timestamp(a + b)),
        (Subtract, Timestamp(a), Duration(b)) => Ok(Timestamp(a - b)),
        (Subtract, Timestamp(a), Timestamp(b)) | (Subtract, Duration(a), Duration(b)) => {
            Ok(Duration(a - b))
        }
        (Add, Duration(a), Duration(b)) => Ok(Duration(a + b)),
        (And, Boolean(a), Boolean(b)) => Ok(Boolean(a && b)),
        (Or, Boolean(a), Boolean(b)) => Ok(Boolean(a || b)),
        _ => Err(error("invalid binary operands")),
    }
}

pub(crate) fn aggregate(
    function: AggregateIr,
    values: Vec<Value>,
    count: usize,
) -> EvalResult<Value> {
    if function == AggregateIr::Count {
        return Ok(Value::number(count));
    }
    let numbers = values
        .into_iter()
        .map(|value| {
            value.required()?;
            match value {
                Value::Number(n) => Ok(n),
                _ => Err(error("aggregate requires numbers")),
            }
        })
        .collect::<EvalResult<Vec<_>>>()?;
    Ok(match function {
        AggregateIr::Count => unreachable!(),
        AggregateIr::Sum => Value::Number(numbers.iter().fold(Exact::integer(0), |a, b| a.add(b))),
        AggregateIr::Min => numbers
            .into_iter()
            .min()
            .map(Value::Number)
            .unwrap_or(Value::Missing),
        AggregateIr::Max => numbers
            .into_iter()
            .max()
            .map(Value::Number)
            .unwrap_or(Value::Missing),
    })
}
