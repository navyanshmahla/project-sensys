//! The tool-call event pack: event kinds, schemas and event values for agent
//! tool calls. Tool calls are not special to the core IR; they are one set
//! of declared event kinds that front ends (`.sensys`, the Python SDK) and
//! runtimes share. Other packs (swarm messages, spawns) follow the same shape.
//!
//! Each kind is keyed by `tool`, with one variant per declared tool:
//!
//! | kind             | common fields                                  | per tool        |
//! |------------------|------------------------------------------------|-----------------|
//! | `tool_proposed`  | tool, status, tool_call_id, step, metadata     | args            |
//! | `tool_completed` | same                                           | args, result    |
//! | `tool_failed`    | same                                           | args, error?    |

use super::eval::CoreEvent;
#[cfg(test)]
use super::eval::CoreInput;
use super::ir::{EventKindDecl, EventVariant, FieldMatch, Op, Trigger, Window};
use crate::core_ir::value::Value;
#[cfg(test)]
use crate::oracle::{Event, EventStatus, Input};
use crate::core_ir::ir::{FieldSchemaIr, LiteralIr, TypeIr};
use crate::logical_plan::ir::{ToolSchemaIr};
use num_bigint::BigInt;
use std::collections::BTreeMap;

pub(crate) const PROPOSED: &str = "tool_proposed";
pub(crate) const COMPLETED: &str = "tool_completed";
pub(crate) const FAILED: &str = "tool_failed";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolStatus {
    Proposed,
    Completed,
    Failed,
}

impl ToolStatus {
    pub(crate) fn kind(self) -> &'static str {
        match self {
            Self::Proposed => PROPOSED,
            Self::Completed => COMPLETED,
            Self::Failed => FAILED,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

pub(crate) fn field(name: &str, ty: TypeIr, optional: bool) -> FieldSchemaIr {
    FieldSchemaIr {
        name: name.into(),
        ty,
        optional,
        default: None,
    }
}

fn object(fields: &[FieldSchemaIr]) -> TypeIr {
    TypeIr::Object {
        fields: fields.to_vec(),
    }
}

/// `metadata`: who and when, shared by every event pack.
pub(crate) fn metadata_field() -> FieldSchemaIr {
    field(
        "metadata",
        object(&[
            // From the runtime's payload, so possibly absent.
            field("agent_id", TypeIr::String, true),
            field("run_id", TypeIr::String, true),
            field("timestamp", TypeIr::Timestamp, false),
        ]),
        false,
    )
}

/// The fields every tool event has; a program may declare more.
pub(crate) const STANDARD: [&str; 5] = ["tool", "status", "tool_call_id", "step", "metadata"];

/// `withheld`: a completed call whose result was kept out of the model's
/// context. False unless the event says otherwise.
pub(crate) fn withheld_field() -> FieldSchemaIr {
    FieldSchemaIr {
        name: "withheld".into(),
        ty: TypeIr::Boolean,
        optional: false,
        default: Some(super::ir::CoreExpr::Literal { value: LiteralIr::Boolean(false) }),
    }
}

/// The three tool kinds, with one variant per tool.
pub(crate) fn tool_event_kinds(tools: &[ToolSchemaIr]) -> Vec<EventKindDecl> {
    tool_event_kinds_with(tools, &|_| Vec::new())
}

/// `tool_event_kinds`, with the extra common fields `extra` gives each kind.
pub(crate) fn tool_event_kinds_with(
    tools: &[ToolSchemaIr],
    extra: &dyn Fn(ToolStatus) -> Vec<FieldSchemaIr>,
) -> Vec<EventKindDecl> {
    let common = [
        field("tool", TypeIr::String, false),
        field("status", TypeIr::String, false),
        field("tool_call_id", TypeIr::String, false),
        field("step", TypeIr::Number, false),
        metadata_field(),
    ];
    let kind =
        |status: ToolStatus, extra_variant: &dyn Fn(&ToolSchemaIr) -> Vec<FieldSchemaIr>| EventKindDecl {
            name: status.kind().into(),
            fields: common.iter().cloned().chain(extra(status)).collect(),
            key: Some("tool".into()),
            variants: tools
                .iter()
                .map(|t| EventVariant {
                    key: t.name.clone(),
                    fields: extra_variant(t),
                    origin: None,
                })
                .collect(),
        };
    vec![
        kind(ToolStatus::Proposed, &|t| {
            vec![field("args", object(&t.args), false)]
        }),
        kind(ToolStatus::Completed, &|t| {
            vec![
                field("args", object(&t.args), false),
                field("result", object(&t.result), false),
            ]
        }),
        kind(ToolStatus::Failed, &|t| {
            vec![
                field("args", object(&t.args), false),
                field("error", TypeIr::Any, true),
            ]
        }),
    ]
}

/// The tools declared by a program's tool kinds, if it has them.
pub(crate) fn declared_tools(kinds: &[EventKindDecl]) -> Option<Vec<ToolSchemaIr>> {
    let find = |status: ToolStatus| kinds.iter().find(|k| k.name == status.kind());
    let (proposed, completed) = (find(ToolStatus::Proposed)?, find(ToolStatus::Completed)?);
    let fields = |kind: &EventKindDecl, tool: &str, name: &str| -> Vec<FieldSchemaIr> {
        kind.variants
            .iter()
            .find(|v| v.key == tool)
            .and_then(|v| v.fields.iter().find(|f| f.name == name))
            .and_then(|f| match &f.ty {
                TypeIr::Object { fields } => Some(fields.clone()),
                _ => None,
            })
            .unwrap_or_default()
    };
    Some(
        proposed
            .variants
            .iter()
            .map(|v| ToolSchemaIr {
                name: v.key.clone(),
                args: fields(proposed, &v.key, "args"),
                result: fields(completed, &v.key, "result"),
            })
            .collect(),
    )
}

pub(crate) fn tool_match(tool: &str) -> FieldMatch {
    FieldMatch {
        path: vec!["tool".into()],
        value: LiteralIr::String(tool.into()),
    }
}

/// The tool a trigger or scan is narrowed to, if any.
pub(crate) fn matched_tool(matching: &[FieldMatch]) -> Option<&str> {
    matching.iter().find_map(|m| match &m.value {
        LiteralIr::String(s) if m.path == ["tool"] => Some(s.as_str()),
        _ => None,
    })
}

/// A rule trigger on proposals of `tool`.
pub(crate) fn tool_trigger(tool: &str, filters: Vec<super::ir::CoreExpr>) -> Trigger {
    Trigger {
        kind: PROPOSED.into(),
        matching: vec![tool_match(tool)],
        filters,
    }
}

/// History of `tool` calls with `status`.
pub(crate) fn tool_scan(tool: &str, status: ToolStatus, alias: &str, window: Option<Window>) -> Op {
    Op::Scan {
        kind: status.kind().into(),
        alias: alias.into(),
        matching: vec![tool_match(tool)],
        window,
    }
}

/// The value paths see for a tool event: the payload (args, result, error,
/// metadata, …) with the engine fields written over it.
pub(crate) fn event_value(
    tool: &str,
    status: ToolStatus,
    step: u64,
    timestamp: &BigInt,
    tool_call_id: &str,
    payload: &BTreeMap<String, Value>,
) -> Value {
    let mut fields = payload.clone();
    fields.insert("tool".into(), Value::String(tool.into()));
    fields.insert("step".into(), Value::number(step));
    fields.insert("tool_call_id".into(), Value::String(tool_call_id.into()));
    fields.insert("status".into(), Value::String(status.name().into()));
    let mut metadata = match fields.remove("metadata") {
        Some(Value::Record(fields)) => fields,
        _ => BTreeMap::new(),
    };
    metadata.insert("timestamp".into(), Value::Timestamp(timestamp.clone()));
    fields.insert("metadata".into(), Value::Record(metadata));
    Value::Record(fields)
}

/// A tool event as a log entry.
pub(crate) fn tool_event(
    tool: &str,
    status: ToolStatus,
    step: u64,
    timestamp: &BigInt,
    tool_call_id: &str,
    payload: &BTreeMap<String, Value>,
) -> CoreEvent {
    CoreEvent {
        kind: status.kind().into(),
        step,
        time: timestamp.clone(),
        id: tool_call_id.into(),
        value: event_value(tool, status, step, timestamp, tool_call_id, payload),
    }
}

/// A tool-call input as core IR: earlier events become log entries; the
/// decided event is always a proposal.
#[cfg(test)]
pub(crate) fn tool_input(input: &Input) -> CoreInput {
    CoreInput {
        event: core_event(&input.event, true),
        history: input
            .history
            .iter()
            .map(|e| core_event(e, false))
            .collect(),
        environment: input.environment.clone(),
    }
}

#[cfg(test)]
fn core_event(event: &Event, decided: bool) -> CoreEvent {
    let status = match event.status {
        EventStatus::Proposed => ToolStatus::Proposed,
        EventStatus::Completed => ToolStatus::Completed,
        EventStatus::Failed => ToolStatus::Failed,
    };
    let mut core = tool_event(
        &event.tool,
        status,
        event.step,
        &event.timestamp,
        &event.tool_call_id,
        &event.payload,
    );
    if decided {
        core.kind = ToolStatus::Proposed.kind().into();
    }
    core
}
