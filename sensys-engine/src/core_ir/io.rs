//! Values as JSON, for evaluating programs from other languages.
//!
//! Decoding follows the declared schema, and is strict. Unknown fields and
//! wrong types are errors, and so is a missing required field.
//! - Numbers are exact. A JSON number is read from its own text with every
//!   digit kept (`0.1` is 1/10; serde_json's `arbitrary_precision`), and
//!   strings may be decimals (`"1.5"`) or fractions (`"3/20"`). Exponent
//!   notation (`1e5`) is refused.
//! - Timestamps and durations are integer nanoseconds.
//! - An absent optional field is MISSING.
//!
//! Encoding writes strings, booleans, null, arrays and records as plain
//! JSON. The values that plain JSON would blur are tagged: `{"$number":
//! "3/20"}`, `{"$timestamp": "…"}`, `{"$duration": "…"}`, and `{"$missing":
//! true}`. Field names never start with `$`.
//!
//! Tool events are `{tool, status, step, timestamp, tool_call_id, args,
//! result?, error?, agent_id?, run_id?}`. Messages are `{kind: "message",
//! id, step, timestamp, from, to?, text, agent_id?, run_id?}`. Either may
//! carry the extra fields the program declares for its kind (`withheld`,
//! …); an absent one takes its default. An event whose envelope is wrong
//! (not an object, no step, …) is an error. One that breaks the program's
//! schema (an unknown tool, a wrongly typed argument) is malformed: see
//! `eval::admit`.

use super::eval::admit::Malformed;
use super::eval::{CoreEvaluation, CoreEvent, CoreInput};
use super::explain::{explain, Explanation};
use super::ir::*;
use super::messages::{self, message_event, MESSAGE};
use super::tools::{self, tool_event, ToolStatus};
use crate::core_ir::value::{literal, Exact};
use crate::core_ir::value::{Fault, Outcome, Value};
use num_bigint::BigInt;
use serde_json::{json, Map, Value as Json};
use std::collections::BTreeMap;

/// A decoded decision input, or the reasons its event is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decoded {
    Input(Box<CoreInput>),
    Malformed(Vec<Malformed>),
}

/// Why an event's JSON could not become an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EventError {
    /// The envelope is wrong: a caller bug, never a decision.
    Envelope(String),
    /// The event breaks the program's schema.
    Malformed(Vec<Malformed>),
}

impl std::fmt::Display for EventError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Envelope(message) => f.write_str(message),
            Self::Malformed(reasons) => {
                let text: Vec<String> = reasons.iter().map(|r| r.to_string()).collect();
                f.write_str(&text.join("; "))
            }
        }
    }
}

impl From<String> for EventError {
    fn from(message: String) -> Self {
        Self::Envelope(message)
    }
}

/// `{event, history?, environment?}` for a tool-event program. A malformed
/// history event is an error: it could never have been stored.
pub(crate) fn decode_input(program: &CoreProgram, input: &Json) -> Result<Decoded, String> {
    let input = object(input, "input")?;
    known(input, &["event", "history", "environment"], "input")?;
    let history = match input.get("history") {
        None => Vec::new(),
        Some(Json::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, e)| decode_event(program, e, false).map_err(|m| format!("history[{i}]: {m}")))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("input: `history` must be an array".into()),
    };
    let environment = decode_environment(program, input.get("environment"))?;
    let event = match decode_event(program, input.get("event").ok_or("input: missing `event`")?, true) {
        Ok(event) => event,
        Err(EventError::Envelope(message)) => return Err(message),
        Err(EventError::Malformed(reasons)) => return Ok(Decoded::Malformed(reasons)),
    };
    Ok(Decoded::Input(Box::new(CoreInput {
        event,
        history,
        environment,
    })))
}

/// The environment, with defaults filled in; `None` is `{}`.
pub(crate) fn decode_environment(
    program: &CoreProgram,
    json: Option<&Json>,
) -> Result<Value, String> {
    let empty = Json::Object(Map::new());
    decode_fields(&program.environment, json.unwrap_or(&empty), "environment", true)
}

/// One event: a tool event, or with `kind: "message"` a message. A
/// `decided` tool event without a `status` is a proposal.
pub(crate) fn decode_event(
    program: &CoreProgram,
    json: &Json,
    decided: bool,
) -> Result<CoreEvent, EventError> {
    let at = if decided { "event" } else { "history event" };
    let e = object(json, at)?;
    let string = |key: &str| -> Result<String, String> {
        match e.get(key) {
            Some(Json::String(s)) => Ok(s.clone()),
            Some(_) => Err(format!("{at}: `{key}` must be a string")),
            None => Err(format!("{at}: missing `{key}`")),
        }
    };
    let message = match e.get("kind") {
        None => false,
        Some(Json::String(kind)) if kind == MESSAGE => true,
        Some(_) => return Err(format!("{at}: `kind` is `{MESSAGE}`, or absent for a tool event").into()),
    };
    // What the event is, before its fields are read.
    let (kind_name, status, id_key) = if message {
        (MESSAGE, None, "id")
    } else {
        let status = match (e.get("status"), decided) {
            (None, true) => ToolStatus::Proposed,
            (Some(s), _) => serde_json::from_value::<ToolStatus>(s.clone())
                .map_err(|_| format!("{at}: `status` is proposed, completed or failed"))?,
            (None, false) => return Err(format!("{at}: missing `status`").into()),
        };
        (status.kind(), Some(status), "tool_call_id")
    };
    let kind = program.event_kinds.iter().find(|k| k.name == kind_name);
    let standard: &[&str] = if message { &messages::STANDARD } else { &tools::STANDARD };
    // Fields the program declares beyond the pack's own.
    let extra: Vec<&FieldSchemaIr> = kind
        .map(|k| k.fields.iter().filter(|f| !standard.contains(&f.name.as_str())).collect())
        .unwrap_or_default();
    let mut allowed: Vec<&str> = if message {
        vec!["kind", "id", "step", "timestamp", "from", "to", "text", "agent_id", "run_id"]
    } else {
        vec!["tool", "status", "step", "timestamp", "tool_call_id", "args", "result", "error", "agent_id", "run_id"]
    };
    allowed.extend(extra.iter().map(|f| f.name.as_str()));
    known(e, &allowed, at)?;

    let tool = if message { None } else { Some(string("tool")?) };
    let step = e
        .get("step")
        .and_then(Json::as_u64)
        .ok_or_else(|| format!("{at}: `step` must be a non-negative integer"))?;
    let timestamp = integer(
        e.get("timestamp")
            .ok_or_else(|| format!("{at}: missing `timestamp`"))?,
    )
    .ok_or_else(|| format!("{at}: `timestamp` must be integer nanoseconds"))?;
    let id = string(id_key)?;

    let kind =
        kind.ok_or_else(|| malformed(Malformed::UnknownKind { kind: kind_name.into() }))?;
    let mut payload = BTreeMap::new();
    let mut reasons = Vec::new();
    let mut fields: Vec<(&FieldSchemaIr, String)> = Vec::new();
    match (&tool, status) {
        (Some(tool), Some(status)) => {
            let variant = kind.variants.iter().find(|v| &v.key == tool).ok_or_else(|| {
                malformed(Malformed::UnknownVariant { field: "tool".into(), value: tool.clone() })
            })?;
            fields.extend(variant.fields.iter().map(|f| (f, format!("{tool}.{}", f.name))));
            for key in ["args", "result", "error"] {
                if e.contains_key(key) && !variant.fields.iter().any(|f| f.name == key) {
                    reasons.push(Malformed::schema(format!("a {} event has no `{key}`", status.name())));
                }
            }
        }
        _ => {
            payload.insert("from".into(), Value::String(string("from")?));
            payload.insert("text".into(), Value::String(string("text")?));
            if e.contains_key("to") {
                payload.insert("to".into(), Value::String(string("to")?));
            }
        }
    }
    fields.extend(extra.iter().map(|f| (*f, f.name.clone())));
    for (field, at) in fields {
        match (e.get(&field.name), &field.default) {
            (Some(v), _) => match decode(&field.ty, v, &at) {
                Ok(value) => {
                    payload.insert(field.name.clone(), value);
                }
                Err(message) => reasons.push(Malformed::schema(message)),
            },
            (None, Some(default)) => match constant(default) {
                Some(value) => {
                    payload.insert(field.name.clone(), value);
                }
                None => reasons.push(Malformed::schema(format!("`{at}`: unsupported default"))),
            },
            (None, None) if field.optional || matches!(field.ty, TypeIr::Optional { .. }) => {}
            (None, None) => reasons.push(Malformed::schema(format!("missing `{}`", field.name))),
        }
    }
    if !reasons.is_empty() {
        return Err(EventError::Malformed(reasons));
    }
    let mut metadata = BTreeMap::new();
    for key in ["agent_id", "run_id"] {
        if e.contains_key(key) {
            metadata.insert(key.to_string(), Value::String(string(key)?));
        }
    }
    payload.insert("metadata".into(), Value::Record(metadata));
    Ok(match (tool, status) {
        (Some(tool), Some(status)) => tool_event(&tool, status, step, &timestamp, &id, &payload),
        _ => message_event(&id, step, &timestamp, &payload),
    })
}

fn malformed(reason: Malformed) -> EventError {
    EventError::Malformed(vec![reason])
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

/// `{outputs, rules: [{id, outcome, emitted, fault}], malformed,
/// explanation: {outputs: {name: {value, deciding, overridden, defaulted,
/// conflict}}, notes}}`. `event` is the decided event, when it decoded.
pub(crate) fn encode_evaluation(
    program: &CoreProgram,
    event: Option<&CoreEvent>,
    result: &CoreEvaluation,
) -> Json {
    let Explanation { outputs, malformed, notes } = explain(program, event, result);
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
        "malformed": malformed.iter().map(|m| {
            let mut reason = serde_json::to_value(m).expect("reasons serialize");
            reason["message"] = json!(m.to_string());
            reason
        }).collect::<Vec<_>>(),
        "explanation": {
            "outputs": outputs.iter().map(|(name, o)| (name.clone(), json!({
                "value": encode(&o.value),
                "deciding": o.deciding,
                "overridden": o.overridden,
                "defaulted": o.defaulted,
                "conflict": o.conflict,
            }))).collect::<Map<_, _>>(),
            "notes": notes,
        },
    })
}
