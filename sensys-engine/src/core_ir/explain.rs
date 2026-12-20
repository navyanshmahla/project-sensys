//! Why a decision came out as it did, derived from an evaluation.
//!
//! For each output: the rules whose emitted value is the combined value
//! (`deciding`), the rules that emitted something else (`overridden`),
//! whether the default applied because no rule emitted, and whether the
//! applicable rules disagreed (`conflict`). Nothing here changes a result.

use super::eval::admit::Malformed;
use super::eval::{CoreEvaluation, CoreEvent};
use super::ir::CoreProgram;
use crate::optimizer::reference::Value;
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
}

/// Something worth knowing that does not change the result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "note", rename_all = "snake_case")]
pub(crate) enum Note {
    /// The program lists its agents and the event's `metadata.agent_id` is
    /// absent or not one of them.
    UnknownAgent { agent_id: Option<String> },
}

pub(crate) fn explain(
    program: &CoreProgram,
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
            let explanation = OutputExplanation {
                deciding: ids(true),
                overridden: ids(false),
                defaulted: emitted.is_empty() && !malformed,
                conflict: emitted.windows(2).any(|pair| pair[0].1 != pair[1].1),
                value,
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
