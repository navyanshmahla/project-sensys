//! What a cube says about one variable, whether some value satisfies it, and
//! that value (the witness).
use crate::optimizer::reference::value::binary;
use crate::optimizer::reference::{Exact, Value};
use crate::core_ir::ir::BinaryOpIr;
use num_bigint::BigInt;

/// Scalar types the checker understands; every other type is opaque.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VarType {
    Number,
    String,
    Boolean,
    Duration,
}

impl VarType {
    /// Whether `value` has this type (`==` between different types is false).
    pub fn admits(self, value: &Value) -> bool {
        matches!(
            (self, value),
            (Self::Number, Value::Number(_))
                | (Self::String, Value::String(_))
                | (Self::Boolean, Value::Boolean(_))
                | (Self::Duration, Value::Duration(_))
        )
    }

    /// Whether `<`, `<=`, `>`, `>=` are understood (strings are left opaque).
    pub fn ordered(self) -> bool {
        matches!(self, Self::Number | Self::Duration)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CmpOp {
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
}

impl CmpOp {
    pub fn from_ir(op: BinaryOpIr) -> Option<Self> {
        Some(match op {
            BinaryOpIr::Eq => Self::Eq,
            BinaryOpIr::Neq => Self::Neq,
            BinaryOpIr::Lt => Self::Lt,
            BinaryOpIr::Lte => Self::Lte,
            BinaryOpIr::Gt => Self::Gt,
            BinaryOpIr::Gte => Self::Gte,
            _ => return None,
        })
    }

    /// `!(x op v)` for values of one totally ordered type.
    pub fn negate(self) -> Self {
        match self {
            Self::Eq => Self::Neq,
            Self::Neq => Self::Eq,
            Self::Lt => Self::Gte,
            Self::Lte => Self::Gt,
            Self::Gt => Self::Lte,
            Self::Gte => Self::Lt,
        }
    }

    /// `v op x` as `x op' v`.
    pub fn swap(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Lte => Self::Gte,
            Self::Gt => Self::Lt,
            Self::Gte => Self::Lte,
            other => other,
        }
    }

    pub fn ordering(self) -> bool {
        !matches!(self, Self::Eq | Self::Neq)
    }
}

/// The constraints one cube places on one variable. Values always have the
/// variable's type.
#[derive(Debug, Default)]
pub(crate) struct Constraints<'a> {
    pub missing: bool,
    pub present: bool,
    pub cmps: Vec<(CmpOp, &'a Value)>,
    /// `(positive, set)`: IN (true) or NOT IN (false).
    pub sets: Vec<(bool, &'a [Value])>,
}

/// A satisfying assignment for one variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Witness {
    Missing,
    Value(Value),
}

type Bound = Option<(Value, bool)>;

/// Some value satisfying `c`, or `None` when there is none.
pub(crate) fn solve(ty: VarType, c: &Constraints) -> Option<Witness> {
    if c.missing {
        let needs_value = c.present || !c.cmps.is_empty() || !c.sets.is_empty();
        return (!needs_value).then_some(Witness::Missing);
    }
    let mut allowed: Option<Vec<Value>> = None;
    let mut excluded: Vec<&Value> = Vec::new();
    let (mut lo, mut hi): (Bound, Bound) = (None, None);
    let mut restrict = |set: Vec<Value>| {
        allowed = Some(match allowed.take() {
            None => set,
            Some(prev) => prev.into_iter().filter(|v| set.contains(v)).collect(),
        });
    };
    for &(op, v) in &c.cmps {
        match op {
            CmpOp::Eq => restrict(vec![(*v).clone()]),
            CmpOp::Neq => excluded.push(v),
            CmpOp::Gt | CmpOp::Gte => tighten(&mut lo, v, op == CmpOp::Gt, true),
            CmpOp::Lt | CmpOp::Lte => tighten(&mut hi, v, op == CmpOp::Lt, false),
        }
    }
    for (positive, set) in &c.sets {
        if *positive {
            restrict(set.to_vec());
        } else {
            excluded.extend(set.iter());
        }
    }
    let ok = |x: &Value| {
        let above = lo.as_ref().is_none_or(|(b, strict)| if *strict { x > b } else { x >= b });
        let below = hi.as_ref().is_none_or(|(b, strict)| if *strict { x < b } else { x <= b });
        above && below && !excluded.contains(&x)
    };
    let candidates = match allowed {
        Some(values) => values,
        // `excluded.len() + 1` distinct in-bound candidates: one is not excluded.
        None => candidates(ty, &lo, &hi, excluded.len() + 1),
    };
    candidates.into_iter().find(|x| ok(x)).map(Witness::Value)
}

fn tighten(bound: &mut Bound, v: &Value, strict: bool, lower: bool) {
    let replace = match bound {
        None => true,
        Some((b, s)) => {
            let tighter = if lower { v > b } else { v < b };
            tighter || (v == b && strict && !*s)
        }
    };
    if replace {
        *bound = Some((v.clone(), strict));
    }
}

/// Up to `n` distinct values of `ty`, inside the bounds whenever the bounded
/// range holds at least that many.
fn candidates(ty: VarType, lo: &Bound, hi: &Bound, n: usize) -> Vec<Value> {
    match ty {
        VarType::Boolean => vec![Value::Boolean(false), Value::Boolean(true)],
        VarType::String => (0..n).map(|i| Value::String(format!("v{i}"))).collect(),
        VarType::Duration => integers(lo, hi, n, |v| match v {
            Value::Duration(d) => d.clone(),
            _ => unreachable!("duration bound"),
        })
        .into_iter()
        .map(Value::Duration)
        .collect(),
        VarType::Number => numbers(lo, hi, n),
    }
}

/// Integers from the lower bound up (or the upper bound down).
fn integers(lo: &Bound, hi: &Bound, n: usize, int: impl Fn(&Value) -> BigInt) -> Vec<BigInt> {
    let lo = lo.as_ref().map(|(v, strict)| int(v) + i32::from(*strict));
    let hi = hi.as_ref().map(|(v, strict)| int(v) - i32::from(*strict));
    let n = i64::try_from(n).unwrap_or(i64::MAX);
    match (lo, hi) {
        (Some(lo), hi) => (0..n)
            .map(|i| &lo + i)
            .take_while(|x| hi.as_ref().is_none_or(|h| x <= h))
            .collect(),
        (None, Some(hi)) => (0..n).map(|i| &hi - i).collect(),
        (None, None) => (0..n).map(BigInt::from).collect(),
    }
}

fn arith(op: BinaryOpIr, a: &Value, b: &Value) -> Value {
    binary(op, a.clone(), b.clone()).expect("exact arithmetic on numbers")
}

fn int(i: usize) -> Value {
    Value::Number(Exact::integer(i))
}

/// Rationals: the closed endpoints, then distinct interior points.
fn numbers(lo: &Bound, hi: &Bound, n: usize) -> Vec<Value> {
    let mut out = Vec::new();
    for (v, strict) in [lo, hi].into_iter().flatten() {
        if !strict {
            out.push(v.clone());
        }
    }
    let step = |i: usize| int(i + 1);
    match (lo, hi) {
        (Some((a, _)), Some((b, _))) => {
            if a < b {
                // a + (b - a) * k / (n + 1), k = 1..=n
                let width = arith(BinaryOpIr::Subtract, b, a);
                for k in 1..=n {
                    let part = arith(BinaryOpIr::Divide, &arith(BinaryOpIr::Multiply, &width, &int(k)), &int(n + 1));
                    out.push(arith(BinaryOpIr::Add, a, &part));
                }
            }
        }
        (Some((a, _)), None) => out.extend((0..n).map(|i| arith(BinaryOpIr::Add, a, &step(i)))),
        (None, Some((b, _))) => out.extend((0..n).map(|i| arith(BinaryOpIr::Subtract, b, &step(i)))),
        (None, None) => out.extend((0..n).map(int)),
    }
    out
}
