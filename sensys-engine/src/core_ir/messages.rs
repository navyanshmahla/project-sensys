//! The message event pack: what was said, beside the tool-call pack
//! (`tools`). One kind, `message`:
//!
//! | field    | meaning                                             |
//! |----------|-----------------------------------------------------|
//! | id       | unique in the session, like a `tool_call_id`        |
//! | step     | its place in the session's log                      |
//! | from     | who wrote it: `user`, `agent`, `system`, or a name  |
//! | to       | who it is for, when known                           |
//! | text     | the message                                         |
//! | metadata | agent_id?, run_id?, timestamp                       |
//!
//! A message someone else wrote is appended. A message an agent is about to
//! send is decided first, and appended once it is delivered.

use super::eval::CoreEvent;
use super::ir::{EventKindDecl, FieldSchemaIr, TypeIr};
use super::tools::{field, metadata_field};
use crate::core_ir::value::Value;
use num_bigint::BigInt;
use std::collections::BTreeMap;

pub(crate) const MESSAGE: &str = "message";

/// The fields every message has; a program may declare more.
pub(crate) const STANDARD: [&str; 6] = ["id", "step", "from", "to", "text", "metadata"];

/// The message kind, with `extra` fields after the standard ones.
pub(crate) fn message_kind(extra: Vec<FieldSchemaIr>) -> EventKindDecl {
    let mut fields = vec![
        field("id", TypeIr::String, false),
        field("step", TypeIr::Number, false),
        field("from", TypeIr::String, false),
        field("to", TypeIr::String, true),
        field("text", TypeIr::String, false),
        metadata_field(),
    ];
    fields.extend(extra);
    EventKindDecl { name: MESSAGE.into(), fields, key: None, variants: Vec::new() }
}

/// A message as a log entry. `payload` holds `from`, `text`, `to`,
/// `metadata` and any extra fields.
pub(crate) fn message_event(
    id: &str,
    step: u64,
    timestamp: &BigInt,
    payload: &BTreeMap<String, Value>,
) -> CoreEvent {
    let mut fields = payload.clone();
    fields.insert("id".into(), Value::String(id.into()));
    fields.insert("step".into(), Value::number(step));
    let mut metadata = match fields.remove("metadata") {
        Some(Value::Record(fields)) => fields,
        _ => BTreeMap::new(),
    };
    metadata.insert("timestamp".into(), Value::Timestamp(timestamp.clone()));
    fields.insert("metadata".into(), Value::Record(metadata));
    CoreEvent {
        kind: MESSAGE.into(),
        step,
        time: timestamp.clone(),
        id: id.into(),
        value: Value::Record(fields),
    }
}
