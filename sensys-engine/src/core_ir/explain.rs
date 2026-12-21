//! Why a decision came out as it did, derived from an evaluation.
//!
//! For each output: the rules whose emitted value is the combined value
//! (`deciding`), the rules that emitted something else (`overridden`),
//! whether the default applied because no rule emitted, and whether the
//! applicable rules disagreed (`conflict`). Nothing here changes a result.
//!
//! Each output also gets its `reasons` (one per deciding rule: which check
//! failed, as its author wrote it, and the history events the lets of that
//! check found) and a `message` that says the same in a sentence or two.
//! The message is built from the program and the evaluation alone, so the
//! same decision always reads the same. It is meant to be handed back to
//! the agent that was refused.

use super::eval::admit::Malformed;
use super::eval::{CoreEvaluation, CoreEvent, Found, RuleEvaluation};
use super::ext::Registry;
use super::ir::{CoreExpr, CoreProgram, PathRoot, Rule};
use super::messages::MESSAGE;
use super::tools::{COMPLETED, FAILED, PROPOSED};
use crate::core_ir::value::{Fault, Outcome, Value};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Explanation {
    pub outputs: BTreeMap<String, OutputExplanation>,
    /// Why the decided event was malformed; then no rule ran.
    pub malformed: Vec<Malformed>,
    pub notes: Vec<Note>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputExplanation {
    pub value: Value,
    /// Rule ids, in rule order.
    pub deciding: Vec<String>,
    pub overridden: Vec<String>,
    /// No rule emitted to this output.
    pub defaulted: bool,
    /// The rules that emitted did not all emit the same value.
    pub conflict: bool,
    /// Why, per deciding rule, in rule order.
    pub reasons: Vec<Reason>,
    /// Why, as text.
    pub message: String,
}

/// Why one rule emitted what it did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Reason {
    pub rule: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub outcome: &'static str,
    /// The check that failed or faulted, as written; `None` when the rule
    /// passed or its source is not known.
    pub check: Option<String>,
    /// What went wrong, for an `error` outcome.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The history events found by the lets that check reads.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub found: BTreeMap<String, Vec<Found>>,
    /// The history event being read when a value was missing or an error
    /// happened: the item with no answer, or without the field.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub at: Vec<Found>,
    /// The value that was missing, as a path, for a `missing` outcome.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
}

/// Something worth knowing that does not change the result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "note", rename_all = "snake_case")]
pub(crate) enum Note {
    /// The program lists its agents and the event's `metadata.agent_id` is
    /// absent or not one of them.
    UnknownAgent { agent_id: Option<String> },
}

pub(crate) fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::NotApplicable => "not_applicable",
        Outcome::Pass => "pass",
        Outcome::Fail => "fail",
        Outcome::Missing => "missing",
        Outcome::Error => "error",
    }
}

fn reason(rule: &Rule, result: &RuleEvaluation) -> Reason {
    let check = result.failed.and_then(|index| {
        let origins = rule.origins.as_ref()?;
        let origin = origins.checks.get(index)?;
        Some(origin.shown.as_ref().unwrap_or(&origin.text).trim().to_string())
    });
    // Only what the failing check reads: other lets did not decide it.
    let mut read = Vec::new();
    if let Some(expr) = result.failed.and_then(|index| rule.check.get(index)) {
        expr.walk(&mut |e| {
            if let CoreExpr::Path { root: PathRoot::Let(name), .. } = e {
                read.push(name.as_str());
            }
        });
    }
    Reason {
        rule: rule.id.clone(),
        description: rule.description.clone(),
        outcome: outcome_name(result.outcome),
        check,
        error: match &result.fault {
            Some(Fault::Error(message)) => Some(message.clone()),
            _ => None,
        },
        found: result
            .found
            .iter()
            .filter(|(name, _)| read.contains(&name.as_str()))
            .map(|(name, found)| (name.clone(), found.clone()))
            .collect(),
        at: result.at.clone(),
        missing: result.missing.clone(),
    }
}

/// What a decision on an event of `kind` is about.
fn subject(kind: Option<&str>) -> &'static str {
    match kind {
        Some(PROPOSED) => "tool call",
        Some(COMPLETED) | Some(FAILED) => "tool result",
        Some(MESSAGE) => "message",
        _ => "event",
    }
}

fn sentence(reason: &Reason) -> String {
    let mut text = format!("by {}", reason.rule);
    if !reason.description.is_empty() {
        text.push_str(&format!(" ({})", reason.description.trim_end_matches('.')));
    }
    let items = |found: &[Found]| -> String {
        let items: Vec<String> = found
            .iter()
            .map(|f| match &f.tool {
                Some(tool) => format!("{tool} {}", f.id),
                None => format!("{} {}", f.kind, f.id),
            })
            .collect();
        items.join(", ")
    };
    // The history item a fault is about.
    let on = match reason.at.is_empty() {
        true => String::new(),
        false => format!(" on {}", items(&reason.at)),
    };
    let error = reason.error.as_ref().map(|e| format!(" ({e})")).unwrap_or_default();
    text.push_str(&match (reason.outcome, &reason.check, &reason.missing) {
        ("pass", _, _) => ": it passed".to_string(),
        ("fail", Some(check), _) => format!(": failed `{check}`"),
        ("fail", None, _) => ": a check failed".to_string(),
        ("missing", Some(check), Some(path)) => format!(": `{path}` is missing{on}, and `{check}` needs it"),
        ("missing", None, Some(path)) => format!(": `{path}` is missing{on}"),
        ("missing", Some(check), None) => format!(": a value needed by `{check}` is missing{on}"),
        ("missing", None, None) => format!(": a value it needs is missing{on}"),
        (_, Some(check), _) => format!(": `{check}` could not be evaluated{error}{on}"),
        (_, None, _) => format!(": it could not be evaluated{error}{on}"),
    });
    text.push('.');
    for (name, found) in &reason.found {
        text.push_str(&format!(" `{name}` found: {}.", items(found)));
    }
    text
}

pub(crate) fn explain(
    program: &CoreProgram,
    registry: &Registry,
    event: Option<&CoreEvent>,
    evaluation: &CoreEvaluation,
) -> Explanation {
    let malformed = !evaluation.malformed.is_empty();
    let outputs = program
        .outputs
        .iter()
        .map(|output| {
            let value = evaluation.outputs.get(&output.name).cloned().unwrap_or(Value::Missing);
            let emitted: Vec<(&str, &Value)> = program
                .rules
                .iter()
                .zip(&evaluation.rules)
                .filter(|(rule, _)| rule.emit == output.name && !malformed)
                .filter_map(|(rule, result)| Some((rule.id.as_str(), result.emitted.as_ref()?)))
                .collect();
            let ids = |deciding: bool| -> Vec<String> {
                emitted
                    .iter()
                    .filter(|(_, v)| (**v == value) == deciding)
                    .map(|(id, _)| id.to_string())
                    .collect()
            };
            let deciding = ids(true);
            let reasons: Vec<Reason> = program
                .rules
                .iter()
                .zip(&evaluation.rules)
                .filter(|(rule, _)| deciding.contains(&rule.id))
                .map(|(rule, result)| reason(rule, result))
                .collect();
            let shown = match registry.output(&output.kind) {
                Some(kind) => kind.render(&value),
                None => format!("{value:?}"),
            };
            let message = if malformed {
                let why: Vec<String> = evaluation.malformed.iter().map(|m| m.to_string()).collect();
                format!("{shown}: the event is malformed: {}.", why.join("; "))
            } else if reasons.is_empty() {
                format!("{shown}: no policy applies to this {}.", subject(event.map(|e| e.kind.as_str())))
            } else if reasons.len() > 1 && reasons.iter().all(|r| r.outcome == "pass") {
                format!("{shown}: all {} policies that apply passed.", reasons.len())
            } else {
                let sentences: Vec<String> = reasons.iter().map(sentence).collect();
                format!("{shown} {}", sentences.join("\nAlso "))
            };
            let explanation = OutputExplanation {
                deciding,
                overridden: ids(false),
                defaulted: emitted.is_empty() && !malformed,
                conflict: emitted.windows(2).any(|pair| pair[0].1 != pair[1].1),
                value,
                reasons,
                message,
            };
            (output.name.clone(), explanation)
        })
        .collect();
    let mut notes = Vec::new();
    if let (false, Some(event)) = (program.agents.is_empty(), event) {
        let agent_id = match &event.value {
            Value::Record(fields) => match fields.get("metadata") {
                Some(Value::Record(metadata)) => match metadata.get("agent_id") {
                    Some(Value::String(id)) => Some(id.clone()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        if agent_id.as_ref().is_none_or(|id| !program.agents.contains(id)) {
            notes.push(Note::UnknownAgent { agent_id });
        }
    }
    Explanation {
        outputs,
        malformed: evaluation.malformed.clone(),
        notes,
    }
}
