//! Admission: which events may enter a log, and which decided events are
//! malformed.
//!
//! A log is admitted in order: steps strictly increase, ids are unique, an
//! event is not later than `runtime.max_lateness` behind the newest
//! timestamp, and every event fits its kind's schema. Timestamps may
//! otherwise interleave (agents report on their own clocks).
//!
//! A history event that breaks a rule is rejected and never stored. A decided
//! event that breaks one is *malformed*: no rule runs, every output takes its
//! `runtime.malformed` value (its default when none is declared), and every
//! rule reports `error`.

use super::{CoreEvaluation, CoreEvent, RuleEvaluation};
use crate::core_ir::ext::Registry;
use crate::core_ir::ir::*;
use crate::core_ir::value::literal;
use crate::core_ir::value::{Fault, Outcome, Value};
use num_bigint::BigInt;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const MALFORMED_FAULT: &str = "malformed event";

/// Why an event was not admitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub(crate) enum Malformed {
    /// The program declares no events of this kind.
    UnknownKind { kind: String },
    /// No variant of the kind has this key (an undeclared tool).
    UnknownVariant { field: String, value: String },
    /// A field is absent, undeclared or of the wrong type.
    Schema { message: String },
    StepNotIncreasing { last: u64, step: u64 },
    DuplicateId { id: String },
    /// Older than the newest timestamp by more than `max_lateness`.
    Late { timestamp: String, watermark: String },
}

impl Malformed {
    pub(crate) fn schema(message: impl Into<String>) -> Self {
        Self::Schema { message: message.into() }
    }
}

impl std::fmt::Display for Malformed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownKind { kind } => write!(f, "the program has no `{kind}` events"),
            Self::UnknownVariant { field, value } => write!(f, "unknown {field} `{value}`"),
            Self::Schema { message } => f.write_str(message),
            Self::StepNotIncreasing { last, step } => {
                write!(f, "step {step} does not come after step {last}")
            }
            Self::DuplicateId { id } => write!(f, "event id `{id}` was already used"),
            Self::Late { timestamp, watermark } => write!(
                f,
                "timestamp {timestamp} is too far behind {watermark} (max_lateness)"
            ),
        }
    }
}

/// The admitted end of a log: what the next event is checked against.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Tip {
    pub last_step: Option<u64>,
    /// The newest timestamp admitted.
    pub watermark: Option<BigInt>,
    pub ids: BTreeSet<String>,
}

impl Tip {
    /// The tip of an admitted log, or the first event that breaks a rule.
    pub(crate) fn of(
        program: &CoreProgram,
        history: &[CoreEvent],
    ) -> Result<Self, (usize, Vec<Malformed>)> {
        let mut tip = Self::default();
        for (index, event) in history.iter().enumerate() {
            tip.admit(program, event).map_err(|reasons| (index, reasons))?;
        }
        Ok(tip)
    }

    /// Every rule `event` breaks as the next event; empty when it is fine.
    pub(crate) fn check(&self, program: &CoreProgram, event: &CoreEvent) -> Vec<Malformed> {
        let mut reasons = conforms(program, event);
        if let Some(last) = self.last_step.filter(|last| event.step <= *last) {
            reasons.push(Malformed::StepNotIncreasing { last, step: event.step });
        }
        if self.ids.contains(&event.id) {
            reasons.push(Malformed::DuplicateId { id: event.id.clone() });
        }
        let lateness = program
            .runtime
            .max_lateness
            .as_deref()
            .and_then(|n| n.parse::<BigInt>().ok());
        if let (Some(lateness), Some(watermark)) = (lateness, &self.watermark) {
            if event.time < watermark - lateness {
                reasons.push(Malformed::Late {
                    timestamp: event.time.to_string(),
                    watermark: watermark.to_string(),
                });
            }
        }
        reasons
    }

    /// Append `event` to the log, or say why not. A refused event changes
    /// nothing.
    pub(crate) fn admit(
        &mut self,
        program: &CoreProgram,
        event: &CoreEvent,
    ) -> Result<(), Vec<Malformed>> {
        let reasons = self.check(program, event);
        if !reasons.is_empty() {
            return Err(reasons);
        }
        self.last_step = Some(event.step);
        if self.watermark.as_ref().is_none_or(|w| &event.time > w) {
            self.watermark = Some(event.time.clone());
        }
        self.ids.insert(event.id.clone());
        Ok(())
    }
}

/// Schema problems of one event's value.
pub(crate) fn conforms(program: &CoreProgram, event: &CoreEvent) -> Vec<Malformed> {
    let Some(kind) = program.event_kinds.iter().find(|k| k.name == event.kind) else {
        return vec![Malformed::UnknownKind { kind: event.kind.clone() }];
    };
    let Value::Record(given) = &event.value else {
        return vec![Malformed::schema("the event is not a record")];
    };
    let mut fields: Vec<&FieldSchemaIr> = kind.fields.iter().collect();
    if let Some(key) = &kind.key {
        let value = match given.get(key) {
            Some(Value::String(s)) => s.clone(),
            _ => return vec![Malformed::schema(format!("`{key}` must be a string"))],
        };
        match kind.variants.iter().find(|v| v.key == value) {
            Some(variant) => fields.extend(&variant.fields),
            None => return vec![Malformed::UnknownVariant { field: key.clone(), value }],
        }
    }
    let mut reasons = Vec::new();
    record(&fields, given, "", &mut reasons);
    reasons.extend(crate::core_ir::judgments::scores(event));
    reasons
}

fn record(
    fields: &[&FieldSchemaIr],
    given: &BTreeMap<String, Value>,
    at: &str,
    reasons: &mut Vec<Malformed>,
) {
    let path = |name: &str| if at.is_empty() { name.to_string() } else { format!("{at}.{name}") };
    for name in given.keys() {
        if !fields.iter().any(|f| &f.name == name) {
            reasons.push(Malformed::schema(format!("`{}` is not declared", path(name))));
        }
    }
    for field in fields {
        match given.get(&field.name) {
            None | Some(Value::Missing) => {
                if !field.optional && !matches!(field.ty, TypeIr::Optional { .. }) {
                    reasons.push(Malformed::schema(format!("missing `{}`", path(&field.name))));
                }
            }
            Some(value) => typed(&field.ty, value, &path(&field.name), reasons),
        }
    }
}

fn typed(ty: &TypeIr, value: &Value, at: &str, reasons: &mut Vec<Malformed>) {
    let mut wrong = |what: &str| reasons.push(Malformed::schema(format!("`{at}` must be {what}")));
    match (ty, value) {
        (_, Value::Missing) => wrong("present"),
        (TypeIr::Any, _) => {}
        (TypeIr::Optional { .. }, Value::Null) => {}
        (TypeIr::Optional { inner }, other) => typed(inner, other, at, reasons),
        (TypeIr::String, Value::String(_))
        | (TypeIr::Boolean, Value::Boolean(_))
        | (TypeIr::Null, Value::Null)
        | (TypeIr::Number, Value::Number(_))
        | (TypeIr::Timestamp, Value::Timestamp(_))
        | (TypeIr::Duration, Value::Duration(_)) => {}
        (TypeIr::Array { items }, Value::Array(values)) => {
            for (i, v) in values.iter().enumerate() {
                typed(items, v, &format!("{at}[{i}]"), reasons);
            }
        }
        (TypeIr::Object { fields }, Value::Record(given)) => {
            record(&fields.iter().collect::<Vec<_>>(), given, at, reasons)
        }
        (TypeIr::String, _) => wrong("a string"),
        (TypeIr::Boolean, _) => wrong("a boolean"),
        (TypeIr::Null, _) => wrong("null"),
        (TypeIr::Number, _) => wrong("a number"),
        (TypeIr::Timestamp, _) => wrong("a timestamp"),
        (TypeIr::Duration, _) => wrong("a duration"),
        (TypeIr::Array { .. }, _) => wrong("an array"),
        (TypeIr::Object { .. }, _) => wrong("a record"),
    }
}

/// The evaluation of a malformed decided event: no rule ran.
pub(crate) fn malformed(
    program: &CoreProgram,
    registry: &Registry,
    reasons: Vec<Malformed>,
) -> CoreEvaluation {
    let value = |output: &str| -> Value {
        let declared = program.runtime.malformed.get(output).and_then(|v| literal(v).ok());
        declared.unwrap_or_else(|| {
            let default = program
                .outputs
                .iter()
                .find(|o| o.name == output)
                .and_then(|o| Some((registry.output(&o.kind)?, literal(&o.default).ok()?)));
            default.map_or(Value::Missing, |(kind, default)| kind.combine(&[], &default))
        })
    };
    CoreEvaluation {
        rules: program
            .rules
            .iter()
            .map(|rule| RuleEvaluation {
                rule_id: rule.id.clone(),
                outcome: Outcome::Error,
                emitted: Some(value(&rule.emit)),
                fault: Some(Fault::Error(MALFORMED_FAULT.into())),
                let_values: BTreeMap::new(),
                let_presence: BTreeMap::new(),
                let_evaluations: BTreeMap::new(),
                failed: None,
                found: BTreeMap::new(),
                missing: None,
                at: Vec::new(),
            })
            .collect(),
        outputs: program.outputs.iter().map(|o| (o.name.clone(), value(&o.name))).collect(),
        malformed: reasons,
    }
}
