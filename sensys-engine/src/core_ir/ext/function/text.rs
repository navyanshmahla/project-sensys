//! `matches(text, pattern)` and `text(value)`: exact checks on content.
//!
//! Patterns are the Rust `regex` dialect: matching takes time linear in the
//! text, and there are no backreferences or lookaround. A pattern is a
//! string literal, so a bad one is a compile error, never a runtime fault.

use crate::core_ir::error;
use crate::core_ir::ext::ScalarFn;
use crate::core_ir::ir::{CoreExpr, LiteralIr, TypeIr};
use crate::core_ir::value::{EvalResult, Exact, Value};
use num_bigint::BigInt;
use num_traits::{One, Zero};
use regex::{Regex, RegexBuilder};
use std::collections::HashMap;
use std::sync::Mutex;

/// The largest compiled pattern, in bytes.
const SIZE_LIMIT: usize = 1 << 20;

fn compile(pattern: &str) -> Result<Regex, String> {
    RegexBuilder::new(pattern)
        .size_limit(SIZE_LIMIT)
        .build()
        .map_err(|e| format!("bad pattern `{pattern}`: {e}"))
}

/// Whether `pattern` matches anywhere in `text`.
#[derive(Default)]
pub(crate) struct Matches {
    compiled: Mutex<HashMap<String, Regex>>,
}

impl ScalarFn for Matches {
    fn name(&self) -> &'static str {
        "matches"
    }

    fn arity(&self) -> std::ops::RangeInclusive<usize> {
        2..=2
    }

    fn check(&self, args: &[CoreExpr]) -> Result<(), String> {
        match args.get(1) {
            Some(CoreExpr::Literal { value: LiteralIr::String(pattern) }) => {
                compile(pattern).map(|_| ())
            }
            _ => Err("the pattern of `matches` must be a string literal".into()),
        }
    }

    fn eval(&self, args: Vec<Value>) -> EvalResult<Value> {
        let [Value::String(text), Value::String(pattern)] = args.as_slice() else {
            return Err(error("`matches` takes a string and a pattern"));
        };
        let mut compiled = self.compiled.lock().unwrap_or_else(|e| e.into_inner());
        if !compiled.contains_key(pattern) {
            let regex = compile(pattern).map_err(|message| error(&message))?;
            compiled.insert(pattern.clone(), regex);
        }
        Ok(Value::Boolean(compiled[pattern].is_match(text)))
    }

    fn result_type(&self, _: &[TypeIr]) -> TypeIr {
        TypeIr::Boolean
    }
}

/// A value as text. A string is itself; anything else is JSON with sorted
/// keys and no spaces, so equal values give equal text.
pub(crate) struct Text;

impl ScalarFn for Text {
    fn name(&self) -> &'static str {
        "text"
    }

    fn arity(&self) -> std::ops::RangeInclusive<usize> {
        1..=1
    }

    fn eval(&self, args: Vec<Value>) -> EvalResult<Value> {
        Ok(Value::String(match &args[0] {
            Value::String(s) => s.clone(),
            other => {
                let mut out = String::new();
                write(other, &mut out);
                out
            }
        }))
    }

    fn result_type(&self, _: &[TypeIr]) -> TypeIr {
        TypeIr::String
    }
}

fn write(value: &Value, out: &mut String) {
    match value {
        Value::Missing | Value::Null => out.push_str("null"),
        Value::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::String(s) => out.push_str(&serde_json::Value::String(s.clone()).to_string()),
        Value::Number(n) => out.push_str(&number(n)),
        Value::Timestamp(t) | Value::Duration(t) => out.push_str(&t.to_string()),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out);
            }
            out.push(']');
        }
        Value::Record(fields) => {
            out.push('{');
            for (i, (name, field)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::Value::String(name.clone()).to_string());
                out.push(':');
                write(field, out);
            }
            out.push('}');
        }
    }
}

/// A number as a decimal when it has a finite one, else as `n/d`.
fn number(n: &Exact) -> String {
    let (numerator, denominator) = (n.numerator(), n.denominator());
    if denominator.is_one() {
        return numerator.to_string();
    }
    // A finite decimal needs a denominator made of 2s and 5s only.
    let mut rest = denominator.clone();
    let mut scale = 0usize;
    for prime in [2u8, 5] {
        let prime = BigInt::from(prime);
        let mut count = 0;
        while (&rest % &prime).is_zero() {
            rest /= &prime;
            count += 1;
        }
        scale = scale.max(count);
    }
    if !rest.is_one() {
        return format!("{numerator}/{denominator}");
    }
    let scaled = numerator * BigInt::from(10u8).pow(scale as u32) / denominator;
    let digits = format!("{:0>width$}", scaled.magnitude().to_string(), width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    let sign = if scaled < BigInt::zero() { "-" } else { "" };
    format!("{sign}{whole}.{fraction}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Value {
        Value::String(text.into())
    }

    #[test]
    fn a_pattern_matches_anywhere_in_the_text() {
        let matches = Matches::default();
        let key = r"sk-[A-Za-z0-9]{8,}";
        let run = |text: &str| matches.eval(vec![s(text), s(key)]);
        assert_eq!(run("token sk-abcdEFGH1234 here"), Ok(Value::Boolean(true)));
        assert_eq!(run("token sk-abc here"), Ok(Value::Boolean(false)));
        assert_eq!(run(""), Ok(Value::Boolean(false)));
        // The second call used the cached pattern.
        assert_eq!(matches.compiled.lock().unwrap().len(), 1);
    }

    #[test]
    fn matching_something_that_is_not_text_is_an_error() {
        let matches = Matches::default();
        for value in [Value::number(3), Value::Null, Value::Boolean(true), Value::record([])] {
            assert!(matches!(matches.eval(vec![value, s("a")]), Err(crate::core_ir::value::Fault::Error(_))));
        }
    }

    #[test]
    fn patterns_are_checked_before_a_program_runs() {
        let literal = |text: &str| CoreExpr::Literal { value: LiteralIr::String(text.into()) };
        let matches = Matches::default();
        assert!(matches.check(&[literal("x"), literal("a+")]).is_ok());
        assert!(matches.check(&[literal("x"), literal("(")]).is_err());
        // No backreferences: matching must stay linear.
        assert!(matches.check(&[literal("x"), literal(r"(a)\1")]).is_err());
        // The pattern is not computed at run time.
        assert!(matches.check(&[literal("x"), CoreExpr::Array { items: vec![] }]).is_err());
        // A pattern that compiles to something huge is refused.
        assert!(matches.check(&[literal("x"), literal(r"\pL{1000}{1000}")]).is_err());
    }

    #[test]
    fn text_is_the_string_itself_or_canonical_json() {
        let text = |value: Value| match Text.eval(vec![value]) {
            Ok(Value::String(s)) => s,
            other => panic!("{other:?}"),
        };
        assert_eq!(text(s("a \"b\"\n")), "a \"b\"\n");
        let half = Value::Number(Exact::new(-5, 2).unwrap());
        let third = Value::Number(Exact::new(1, 3).unwrap());
        let small = Value::Number(Exact::new(1, 40).unwrap());
        let record = Value::record([
            ("z", Value::Array(vec![half, third, small, Value::number(7)])),
            ("a", s("x\ny")),
            ("ok", Value::Boolean(true)),
            ("none", Value::Null),
        ]);
        assert_eq!(
            text(record),
            r#"{"a":"x\ny","none":null,"ok":true,"z":[-2.5,1/3,0.025,7]}"#
        );
    }
}
