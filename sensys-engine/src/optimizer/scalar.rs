use crate::core_ir::ir::{BinaryOpIr, ExactNumberIr, LiteralIr, UnaryOpIr};
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{Signed, Zero};
use std::cmp::Ordering;

fn rational(value: &ExactNumberIr) -> Option<(BigInt, BigInt)> {
    // Bound compiler work; larger constants remain runtime expressions.
    if value.numerator.len() > 4096 || value.denominator.len() > 4096 {
        return None;
    }
    let n = value.numerator.parse::<BigInt>().ok()?;
    let d = value.denominator.parse::<BigInt>().ok()?;
    if d.is_zero() {
        return None;
    }
    Some((n * d.signum(), d.abs()))
}

fn number(n: BigInt, d: BigInt) -> Option<LiteralIr> {
    if d.is_zero() {
        return None;
    }
    let gcd = n.gcd(&d);
    let sign = d.signum();
    Some(LiteralIr::Number(ExactNumberIr {
        numerator: ((n / &gcd) * &sign).to_string(),
        denominator: ((d / &gcd) * sign).to_string(),
    }))
}

pub(super) fn unary(op: UnaryOpIr, value: &LiteralIr) -> Option<LiteralIr> {
    match op {
        UnaryOpIr::Not => match value {
            LiteralIr::Boolean(b) => Some(LiteralIr::Boolean(!b)),
            _ => None,
        },
        UnaryOpIr::Negate | UnaryOpIr::Positive => match value {
            LiteralIr::Number(n) => {
                let (n, d) = rational(n)?;
                number(if op == UnaryOpIr::Negate { -n } else { n }, d)
            }
            _ => None,
        },
        UnaryOpIr::Exists => Some(LiteralIr::Boolean(true)),
        UnaryOpIr::NotExists => Some(LiteralIr::Boolean(false)),
    }
}

pub(super) fn binary(op: BinaryOpIr, left: &LiteralIr, right: &LiteralIr) -> Option<LiteralIr> {
    use BinaryOpIr::*;
    match op {
        Add | Subtract | Multiply | Divide => match (left, right) {
            (LiteralIr::Number(l), LiteralIr::Number(r)) => {
                let (a, b) = rational(l)?;
                let (c, d) = rational(r)?;
                match op {
                    Add => number(&a * &d + &c * &b, b * d),
                    Subtract => number(&a * &d - &c * &b, b * d),
                    Multiply => number(a * c, b * d),
                    Divide => number(a * d, b * c),
                    _ => unreachable!(),
                }
            }
            (LiteralIr::Duration { nanoseconds: a }, LiteralIr::Duration { nanoseconds: b })
                if matches!(op, Add | Subtract) =>
            {
                let a = a.parse::<BigInt>().ok()?;
                let b = b.parse::<BigInt>().ok()?;
                Some(LiteralIr::Duration {
                    nanoseconds: (if op == Add { a + b } else { a - b }).to_string(),
                })
            }
            _ => None,
        },
        Eq | Neq | Gt | Gte | Lt | Lte => {
            let order = match (left, right) {
                (LiteralIr::Number(l), LiteralIr::Number(r)) => {
                    let (a, b) = rational(l)?;
                    let (c, d) = rational(r)?;
                    Some((a * d).cmp(&(c * b)))
                }
                (LiteralIr::String(a), LiteralIr::String(b)) => Some(a.cmp(b)),
                (
                    LiteralIr::Duration { nanoseconds: a },
                    LiteralIr::Duration { nanoseconds: b },
                ) => Some(a.parse::<BigInt>().ok()?.cmp(&b.parse::<BigInt>().ok()?)),
                (LiteralIr::Boolean(a), LiteralIr::Boolean(b)) if matches!(op, Eq | Neq) => {
                    Some(a.cmp(b))
                }
                (LiteralIr::Null, LiteralIr::Null) if matches!(op, Eq | Neq) => {
                    Some(Ordering::Equal)
                }
                (LiteralIr::Null, _) | (_, LiteralIr::Null) if matches!(op, Eq | Neq) => {
                    Some(Ordering::Less)
                }
                _ => None,
            }?;
            Some(LiteralIr::Boolean(match op {
                Eq => order == Ordering::Equal,
                Neq => order != Ordering::Equal,
                Gt => order == Ordering::Greater,
                Gte => order != Ordering::Less,
                Lt => order == Ordering::Less,
                Lte => order != Ordering::Greater,
                _ => unreachable!(),
            }))
        }
        And | Or => match (left, right) {
            (LiteralIr::Boolean(a), LiteralIr::Boolean(b)) => {
                Some(LiteralIr::Boolean(if op == And {
                    *a && *b
                } else {
                    *a || *b
                }))
            }
            _ => None,
        },
        In | NotIn => None,
    }
}
