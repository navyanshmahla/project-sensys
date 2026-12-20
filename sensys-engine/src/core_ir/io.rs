//! Values as JSON, for evaluating programs from other languages.
//!
//! Decoding follows the declared schema, and is strict. Unknown fields and
//! wrong types are errors, and so is a missing required field.
//! - Numbers are exact. Integers and floats are read from their JSON text
//!   (`0.1` is 1/10), and strings may be decimals (`"1.5"`) or fractions
//!   (`"3/20"`).
//! - Timestamps and durations are integer nanoseconds.
//! - An absent optional field is MISSING.
//!
//! Encoding writes strings, booleans, null, arrays and records as plain
//! JSON. The values that plain JSON would blur are tagged: `{"$number":
//! "3/20"}`, `{"$timestamp": "…"}`, `{"$duration": "…"}`, and `{"$missing":
//! true}`. Field names never start with `$`.
//!
//! Tool events are `{tool, status, step, timestamp, tool_call_id, args,
//! result?, error?, agent_id?, run_id?}`.

use super::eval::{CoreEvaluation, CoreEvent, CoreInput};
use super::ir::*;
use super::tools::{tool_event, ToolStatus};
use crate::optimizer::reference::value::{literal, Exact};
use crate::optimizer::reference::{Fault, Outcome, Value};
use num_bigint::BigInt;
use serde_json::{json, Map, Value as Json};
use std::collections::BTreeMap;

/// `{event, history?, environment?}` for a tool-event program.
pub(crate) fn decode_input(program: &CoreProgram, input: &Json) -> Result<CoreInput, String> {
    let input = object(input, "input")?;
    known(input, &["event", "history", "environment"], "input")?;
    let event = decode_tool_event(
        program,
        input.get("event").ok_or("input: missing `event`")?,
        true,
    )?;
    let history = match input.get("history") {
        None => Vec::new(),
        Some(Json::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, e)| {
                decode_tool_event(program, e, false).map_err(|m| format!("history[{i}]: {m}"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("input: `history` must be an array".into()),
    };
    let empty = Json::Object(Map::new());
    let environment = decode_fields(
        &program.environment,
        input.get("environment").unwrap_or(&empty),
        "environment",
        true,
    )?;
    Ok(CoreInput {
        event,
        history,
        environment,
    })
}

fn decode_tool_event(
    program: &CoreProgram,
    json: &Json,
    decided: bool,
) -> Result<CoreEvent, String> {
    let at = if decided { "event" } else { "history event" };
    let e = object(json, at)?;
    known(
        e,
        &[
            "tool",
            "status",
            "step",
            "timestamp",
            "tool_call_id",
            "args",
            "result",
            "error",
            "agent_id",
            "run_id",
        ],
        at,
    )?;
    let string = |key: &str| -> Result<String, String> {
        match e.get(key) {
            Some(Json::String(s)) => Ok(s.clone()),
            Some(_) => Err(format!("{at}: `{key}` must be a string")),
            None => Err(format!("{at}: missing `{key}`")),
        }
    };
    let tool = string("tool")?;
    let status = match (e.get("status"), decided) {
        (None, true) => ToolStatus::Proposed,
        (Some(s), _) => serde_json::from_value::<ToolStatus>(s.clone())
            .map_err(|_| format!("{at}: `status` is proposed, completed or failed"))?,
        (None, false) => return Err(format!("{at}: missing `status`")),
    };
    if decided && status != ToolStatus::Proposed {
        return Err("event: the decided event is a proposal".into());
    }
    let step = e
        .get("step")
        .and_then(Json::as_u64)
        .ok_or_else(|| format!("{at}: `step` must be a non-negative integer"))?;
    let timestamp = integer(
        e.get("timestamp")
            .ok_or_else(|| format!("{at}: missing `timestamp`"))?,
    )
    .ok_or_else(|| format!("{at}: `timestamp` must be integer nanoseconds"))?;
    let tool_call_id = string("tool_call_id")?;

    let kind = program
        .event_kinds
        .iter()
        .find(|k| k.name == status.kind())
        .ok_or_else(|| format!("the program has no `{}` events", status.kind()))?;
    let variant = kind
        .variants
        .iter()
        .find(|v| v.key == tool)
        .ok_or_else(|| format!("{at}: unknown tool `{tool}`"))?;
    let mut payload = BTreeMap::new();
    for field in &variant.fields {
        match e.get(&field.name) {
            Some(v) => {
                payload.insert(
                    field.name.clone(),
                    decode(&field.ty, v, &format!("{tool}.{}", field.name))?,
                );
            }
            None if field.optional => {}
            None => return Err(format!("{at}: missing `{}`", field.name)),
        }
    }
    for key in ["args", "result", "error"] {
        if e.contains_key(key) && !variant.fields.iter().any(|f| f.name == key) {
            return Err(format!("{at}: a {} event has no `{key}`", status.kind()));
        }
    }
    let mut metadata = BTreeMap::new();
    for key in ["agent_id", "run_id"] {
        if e.contains_key(key) {
            metadata.insert(key.to_string(), Value::String(string(key)?));
        }
    }
    payload.insert("metadata".into(), Value::Record(metadata));
    Ok(tool_event(
        &tool,
        status,
        step,
        &timestamp,
        &tool_call_id,
        &payload,
    ))
}

/// A value of type `ty`; `at` names it in errors.
pub(crate) fn decode(ty: &TypeIr, json: &Json, at: &str) -> Result<Value, String> {
    let wrong = |what: &str| Err(format!("`{at}` must be {what}"));
    Ok(match ty {
        TypeIr::Optional { inner } => match json {
            Json::Null => Value::Null,
            other => decode(inner, other, at)?,
        },
        TypeIr::Any => match json {
            Json::Object(fields) => Value::Record(
                fields
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), decode(ty, v, &format!("{at}.{k}"))?)))
                    .collect::<Result<_, String>>()?,
            ),
            Json::Array(items) => Value::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| decode(ty, v, &format!("{at}[{i}]")))
                    .collect::<Result<_, _>>()?,
            ),
            Json::Number(_) => decode(&TypeIr::Number, json, at)?,
            Json::String(s) => Value::String(s.clone()),
            Json::Bool(b) => Value::Boolean(*b),
            Json::Null => Value::Null,
        },
        TypeIr::String => match json {
            Json::String(s) => Value::String(s.clone()),
            _ => return wrong("a string"),
        },
        TypeIr::Boolean => match json {
            Json::Bool(b) => Value::Boolean(*b),
            _ => return wrong("a boolean"),
        },
        TypeIr::Null => match json {
            Json::Null => Value::Null,
            _ => return wrong("null"),
        },
        TypeIr::Number => match number(json) {
            Some(n) => Value::Number(n),
            None => return wrong("an exact number"),
        },
        TypeIr::Timestamp => match integer(json) {
            Some(n) => Value::Timestamp(n),
            None => return wrong("integer nanoseconds"),
        },
        TypeIr::Duration => match integer(json) {
            Some(n) => Value::Duration(n),
            None => return wrong("integer nanoseconds"),
        },
        TypeIr::Array { items } => match json {
            Json::Array(values) => Value::Array(
                values
                    .iter()
                    .enumerate()
                    .map(|(i, v)| decode(items, v, &format!("{at}[{i}]")))
                    .collect::<Result<_, _>>()?,
            ),
            _ => return wrong("an array"),
        },
        TypeIr::Object { fields } => decode_fields(fields, json, at, false)?,
    })
}

/// A record of declared fields. `defaults` fills absent fields from their
/// constant defaults (the environment).
fn decode_fields(
    fields: &[FieldSchemaIr],
    json: &Json,
    at: &str,
    defaults: bool,
) -> Result<Value, String> {
    let given = object(json, at)?;
    let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
    known(given, &names, at)?;
    let mut record = BTreeMap::new();
    for f in fields {
        let value = match (given.get(&f.name), &f.default) {
            (Some(v), _) => decode(&f.ty, v, &format!("{at}.{}", f.name))?,
            (None, Some(default)) if defaults => constant(default)
                .ok_or_else(|| format!("`{at}.{}`: unsupported default", f.name))?,
            (None, _) if f.optional || matches!(f.ty, TypeIr::Optional { .. }) => continue,
            (None, _) => return Err(format!("`{at}`: missing `{}`", f.name)),
        };
        record.insert(f.name.clone(), value);
    }
    Ok(Value::Record(record))
}

/// A constant default: literals, arrays, records and signs.
fn constant(e: &CoreExpr) -> Option<Value> {
    Some(match e {
        CoreExpr::Literal { value } => literal(value).ok()?,
        CoreExpr::Array { items } => {
            Value::Array(items.iter().map(constant).collect::<Option<_>>()?)
        }
        CoreExpr::Record { fields } => Value::Record(
            fields
                .iter()
                .map(|f| Some((f.name.clone(), constant(&f.value)?)))
                .collect::<Option<_>>()?,
        ),
        CoreExpr::Unary {
            op: UnaryOpIr::Positive,
            expr,
        } => constant(expr)?,
        CoreExpr::Unary {
            op: UnaryOpIr::Negate,
            expr,
        } => match constant(expr)? {
            Value::Number(n) => {
                Value::Number(Exact::new(-n.numerator().clone(), n.denominator().clone()).ok()?)
            }
            _ => return None,
        },
        _ => return None,
    })
}

fn object<'a>(json: &'a Json, at: &str) -> Result<&'a Map<String, Json>, String> {
    json.as_object()
        .ok_or_else(|| format!("`{at}` must be an object"))
}

fn known(fields: &Map<String, Json>, allowed: &[&str], at: &str) -> Result<(), String> {
    match fields.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(format!("`{at}` has no field `{k}`")),
        None => Ok(()),
    }
}

fn integer(json: &Json) -> Option<BigInt> {
    let text = match json {
        Json::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        Json::String(s) => s.clone(),
        _ => return None,
    };
    text.parse().ok()
}

/// `5`, `-1.25`, `0.1` (a float's own text), `"3/20"`, `"1.5"`.
fn number(json: &Json) -> Option<Exact> {
    let text = match json {
        Json::Number(n) => n.to_string(),
        Json::String(s) => s.clone(),
        _ => return None,
    };
    if let Some((n, d)) = text.split_once('/') {
        return Exact::new(
            n.trim().parse::<BigInt>().ok()?,
            d.trim().parse::<BigInt>().ok()?,
        )
        .ok();
    }
    if text.contains(['e', 'E']) {
        return None;
    }
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    if whole.is_empty() || whole == "-" || !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let digits: BigInt = format!("{whole}{fraction}").parse().ok()?;
    Exact::new(digits, BigInt::from(10u8).pow(fraction.len() as u32)).ok()
}

pub(crate) fn encode(value: &Value) -> Json {
    match value {
        Value::Missing => json!({"$missing": true}),
        Value::Null => Json::Null,
        Value::Boolean(b) => Json::Bool(*b),
        Value::String(s) => Json::String(s.clone()),
        Value::Number(n) => {
            let text = if n.denominator() == &BigInt::from(1u8) {
                n.numerator().to_string()
            } else {
                format!("{}/{}", n.numerator(), n.denominator())
            };
            json!({ "$number": text })
        }
        Value::Timestamp(t) => json!({ "$timestamp": t.to_string() }),
        Value::Duration(d) => json!({ "$duration": d.to_string() }),
        Value::Array(items) => Json::Array(items.iter().map(encode).collect()),
        Value::Record(fields) => {
            Json::Object(fields.iter().map(|(k, v)| (k.clone(), encode(v))).collect())
        }
    }
}

/// `{outputs, rules: [{id, outcome, emitted, fault}]}`.
pub(crate) fn encode_evaluation(result: &CoreEvaluation) -> Json {
    json!({
        "outputs": result.outputs.iter().map(|(k, v)| (k.clone(), encode(v))).collect::<Map<_, _>>(),
        "rules": result.rules.iter().map(|r| json!({
            "id": r.rule_id,
            "outcome": match r.outcome {
                Outcome::NotApplicable => "not_applicable",
                Outcome::Pass => "pass",
                Outcome::Fail => "fail",
                Outcome::Missing => "missing",
                Outcome::Error => "error",
            },
            "emitted": r.emitted.as_ref().map(encode),
            "fault": match &r.fault {
                None => Json::Null,
                Some(Fault::Missing) => json!("missing"),
                Some(Fault::Error(message)) => json!({ "error": message }),
            },
        })).collect::<Vec<_>>(),
    })
}
