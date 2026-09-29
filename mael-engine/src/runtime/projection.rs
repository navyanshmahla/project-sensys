//! Field-level event hashing and projection.
//!
//! An event is split into fields: the core fields, one marker per section
//! (`args`, `result`, `error`, metadata extras) and one field per top-level key.
//! Each field digest is `H(0x02 || cbor([path, kind, value]))`, and the event hash
//! is the RFC 9162 Merkle root of the digests sorted by path. It does not depend on
//! the bundle. The kernel keeps only some fields plus a multiproof covering the
//! rest, so a kept field can always be checked against the event hash.

use super::merkle::{mth, multiproof, multiproof_root, Hash};
use super::plan::{Keep, KeepSpec};
use super::KernelError;
use crate::artifact::to_canonical_cbor_value;
use crate::ir::{ToolCallIr, ToolCallMetadata, ToolCallStatus};
use crate::value::JsonValue;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const FIELD_DOMAIN: u8 = 0x02;
const KIND_VALUE: u8 = 0;
const KIND_KEYS: u8 = 1;
const KIND_ABSENT: u8 = 2;

/// Section shape recorded for every kept event, so a verifier knows which keys
/// existed even when their values were dropped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum SectionShape {
    Absent,
    /// Non-object value, kept whole in the projected event.
    Opaque,
    Keys {
        keys: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventShape {
    pub args: SectionShape,
    pub result: SectionShape,
    pub error: SectionShape,
    pub metadata: SectionShape,
}

/// A projected event plus what is needed to recompute its event hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectedEvent {
    pub event: ToolCallIr,
    pub shape: EventShape,
    pub field_count: u32,
    pub positions: Vec<u32>,
    #[serde(with = "hash_bytes")]
    pub proof: Vec<Hash>,
}

/// Serializes a hash list as one byte string (CBOR major type 2), not an
/// array of integers.
mod hash_bytes {
    use super::Hash;
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(hashes: &[Hash], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&hashes.concat())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Hash>, D::Error> {
        let bytes = serde_bytes::ByteBuf::deserialize(deserializer)?;
        let (hashes, rest) = bytes.as_chunks::<32>();
        if !rest.is_empty() {
            return Err(D::Error::custom("hash list length is not a multiple of 32"));
        }
        Ok(hashes.to_vec())
    }
}

pub fn status_str(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Proposed => "proposed",
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
    }
}

fn digest(path: &[&str], kind: u8, value: &JsonValue) -> Result<Hash, KernelError> {
    let bytes = to_canonical_cbor_value(&(path, kind, value))
        .map_err(|err| KernelError::Serialization(err.to_string()))?;
    let mut hasher = Sha256::new();
    hasher.update([FIELD_DOMAIN]);
    hasher.update(&bytes);
    Ok(hasher.finalize().into())
}

/// One field of an event.
struct Field<'a> {
    path: Vec<&'a str>,
    digest: Hash,
}

/// Whether `spec` keeps the field at `path`. Core fields and section markers
/// are always kept.
fn keeps(spec: &KeepSpec, path: &[&str]) -> bool {
    match path {
        [_] => true,
        ["args", key] => spec.args.keeps(key),
        ["result", key] => spec.result.keeps(key),
        ["error", key] => spec.error.keeps(key),
        ["metadata", "agent_id" | "run_id" | "timestamp"] => true,
        ["metadata", key] => spec.metadata.keeps(key),
        _ => true,
    }
}

fn push_section<'a>(
    fields: &mut Vec<Field<'a>>,
    name: &'a str,
    value: Option<&'a JsonValue>,
) -> Result<(), KernelError> {
    match value {
        None => fields.push(Field {
            path: vec![name],
            digest: digest(&[name], KIND_ABSENT, &JsonValue::Null)?,
        }),
        Some(JsonValue::Object(object)) => {
            let keys: Vec<&str> = object.keys().map(String::as_str).collect();
            fields.push(Field {
                path: vec![name],
                digest: digest(&[name], KIND_KEYS, &JsonValue::from(keys))?,
            });
            for (key, value) in object {
                fields.push(Field {
                    path: vec![name, key],
                    digest: digest(&[name, key], KIND_VALUE, value)?,
                });
            }
        }
        Some(value) => fields.push(Field {
            path: vec![name],
            digest: digest(&[name], KIND_VALUE, value)?,
        }),
    }
    Ok(())
}

fn core_fields(event: &ToolCallIr) -> Result<Vec<Field<'static>>, KernelError> {
    let core: [(&'static [&'static str], JsonValue); 7] = [
        (&["tool_call_id"], event.tool_call_id.as_str().into()),
        (&["step"], event.step.into()),
        (&["tool"], event.tool.as_str().into()),
        (&["status"], status_str(event.status).into()),
        (
            &["metadata", "agent_id"],
            event.metadata.agent_id.as_str().into(),
        ),
        (
            &["metadata", "run_id"],
            event.metadata.run_id.as_str().into(),
        ),
        (
            &["metadata", "timestamp"],
            event.metadata.timestamp.as_str().into(),
        ),
    ];
    core.into_iter()
        .map(|(path, value)| {
            Ok(Field {
                path: path.to_vec(),
                digest: digest(path, KIND_VALUE, &value)?,
            })
        })
        .collect()
}

fn fields(event: &ToolCallIr) -> Result<Vec<Field<'_>>, KernelError> {
    let mut fields = core_fields(event)?;
    push_section(&mut fields, "args", Some(&event.args))?;
    push_section(&mut fields, "result", event.result.as_ref())?;
    push_section(&mut fields, "error", event.error.as_ref())?;

    let extra_keys: Vec<&str> = event.metadata.extra.keys().map(String::as_str).collect();
    fields.push(Field {
        path: vec!["metadata"],
        digest: digest(&["metadata"], KIND_KEYS, &JsonValue::from(extra_keys))?,
    });
    for (key, value) in &event.metadata.extra {
        fields.push(Field {
            path: vec!["metadata", key],
            digest: digest(&["metadata", key], KIND_VALUE, value)?,
        });
    }

    fields.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(fields)
}

/// Bundle-independent event hash: the run-tree entry for this event. SDKs use
/// it to check full events in their own store against a tree head.
pub fn event_hash(event: &ToolCallIr) -> Result<Hash, KernelError> {
    let digests: Vec<Hash> = fields(event)?
        .into_iter()
        .map(|field| field.digest)
        .collect();
    Ok(mth(&digests))
}

fn shape_of(value: Option<&JsonValue>) -> SectionShape {
    match value {
        None => SectionShape::Absent,
        Some(JsonValue::Object(object)) => SectionShape::Keys {
            keys: object.keys().cloned().collect(),
        },
        Some(_) => SectionShape::Opaque,
    }
}

fn project_section(value: &JsonValue, keep: &Keep) -> JsonValue {
    match value {
        JsonValue::Object(object) => JsonValue::Object(
            object
                .iter()
                .filter(|(key, _)| keep.keeps(key))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Projects `event` to `spec` and returns it with its event hash.
#[cfg(test)]
pub fn project(event: &ToolCallIr, spec: &KeepSpec) -> Result<(ProjectedEvent, Hash), KernelError> {
    let (mut projected, hash) = project_many(event, &[spec])?;
    Ok((projected.remove(0), hash))
}

/// Projects `event` to each spec, hashing its fields once.
pub fn project_many(
    event: &ToolCallIr,
    specs: &[&KeepSpec],
) -> Result<(Vec<ProjectedEvent>, Hash), KernelError> {
    let fields = fields(event)?;
    let digests: Vec<Hash> = fields.iter().map(|field| field.digest).collect();
    let shape = EventShape {
        args: shape_of(Some(&event.args)),
        result: shape_of(event.result.as_ref()),
        error: shape_of(event.error.as_ref()),
        metadata: SectionShape::Keys {
            keys: event.metadata.extra.keys().cloned().collect(),
        },
    };

    let projected = specs
        .iter()
        .map(|spec| {
            let positions: Vec<usize> = fields
                .iter()
                .enumerate()
                .filter_map(|(index, field)| keeps(spec, &field.path).then_some(index))
                .collect();
            // Built field by field so dropped payloads are never copied.
            let projected = ToolCallIr {
                tool_call_id: event.tool_call_id.clone(),
                step: event.step,
                tool: event.tool.clone(),
                status: event.status,
                args: project_section(&event.args, &spec.args),
                result: event
                    .result
                    .as_ref()
                    .map(|result| project_section(result, &spec.result)),
                error: event
                    .error
                    .as_ref()
                    .map(|error| project_section(error, &spec.error)),
                metadata: ToolCallMetadata {
                    agent_id: event.metadata.agent_id.clone(),
                    run_id: event.metadata.run_id.clone(),
                    timestamp: event.metadata.timestamp.clone(),
                    extra: event
                        .metadata
                        .extra
                        .iter()
                        .filter(|(key, _)| spec.metadata.keeps(key))
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect(),
                },
            };
            ProjectedEvent {
                event: projected,
                shape: shape.clone(),
                field_count: digests.len() as u32,
                positions: positions.iter().map(|&position| position as u32).collect(),
                proof: multiproof(&digests, &positions),
            }
        })
        .collect();
    Ok((projected, mth(&digests)))
}

fn check_shape(
    shape: &SectionShape,
    value: Option<&JsonValue>,
    keep: &Keep,
    name: &str,
) -> Result<(), KernelError> {
    let invalid = |reason: &str| KernelError::SnapshotFormat(format!("{name}: {reason}"));
    match (shape, value) {
        (SectionShape::Absent, None) => Ok(()),
        (SectionShape::Opaque, Some(value)) if !value.is_object() => Ok(()),
        (SectionShape::Keys { keys }, Some(JsonValue::Object(object))) => {
            if keys.windows(2).any(|pair| pair[0] >= pair[1]) {
                return Err(invalid("section keys are not sorted"));
            }
            for key in object.keys() {
                if keys.binary_search(key).is_err() {
                    return Err(invalid("kept key missing from section keys"));
                }
            }
            for key in keys.iter().filter(|key| keep.keeps(key)) {
                if !object.contains_key(key) {
                    return Err(invalid("required field was dropped"));
                }
            }
            Ok(())
        }
        _ => Err(invalid("section does not match its shape")),
    }
}

/// Recomputes the event hash of a projected event, requiring every field that
/// `spec` keeps to be present. Fails if the projection was altered.
pub fn verify(projected: &ProjectedEvent, spec: &KeepSpec) -> Result<Hash, KernelError> {
    let event = &projected.event;
    let shape = &projected.shape;
    check_shape(&shape.args, Some(&event.args), &spec.args, "args")?;
    check_shape(&shape.result, event.result.as_ref(), &spec.result, "result")?;
    check_shape(&shape.error, event.error.as_ref(), &spec.error, "error")?;
    let extra = JsonValue::Object(
        event
            .metadata
            .extra
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );
    check_shape(&shape.metadata, Some(&extra), &spec.metadata, "metadata")?;

    // Rebuild the kept fields: core, section markers from the recorded shapes,
    // and every key present in the projection.
    let mut kept: Vec<(Vec<&str>, Hash)> = core_fields(event)?
        .into_iter()
        .map(|field| (field.path, field.digest))
        .collect();
    let sections: [(&str, &SectionShape, Option<&JsonValue>); 4] = [
        ("args", &shape.args, Some(&event.args)),
        ("result", &shape.result, event.result.as_ref()),
        ("error", &shape.error, event.error.as_ref()),
        ("metadata", &shape.metadata, Some(&extra)),
    ];
    for (name, shape, value) in sections {
        let marker = match (shape, value) {
            (SectionShape::Absent, _) => digest(&[name], KIND_ABSENT, &JsonValue::Null)?,
            (SectionShape::Keys { keys }, _) => {
                digest(&[name], KIND_KEYS, &JsonValue::from(keys.clone()))?
            }
            (SectionShape::Opaque, Some(value)) => digest(&[name], KIND_VALUE, value)?,
            (SectionShape::Opaque, None) => unreachable!("checked by check_shape"),
        };
        kept.push((vec![name], marker));
        if let Some(JsonValue::Object(object)) = value {
            for (key, value) in object {
                kept.push((vec![name, key], digest(&[name, key], KIND_VALUE, value)?));
            }
        }
    }
    kept.sort_by(|left, right| left.0.cmp(&right.0));

    if kept.len() != projected.positions.len() {
        return Err(KernelError::SnapshotFormat(
            "projected fields do not match their positions".into(),
        ));
    }
    let known: Vec<(usize, Hash)> = projected
        .positions
        .iter()
        .zip(&kept)
        .map(|(&position, (_, digest))| (position as usize, *digest))
        .collect();
    multiproof_root(projected.field_count as usize, &known, &projected.proof)
        .ok_or_else(|| KernelError::SnapshotFormat("invalid field multiproof".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet};

    fn event() -> ToolCallIr {
        ToolCallIr {
            tool_call_id: "call_1".into(),
            step: 7,
            tool: "verify_refund".into(),
            status: ToolCallStatus::Completed,
            args: json!({ "case_id": "case_123", "notes": "x".repeat(500) }),
            result: Some(json!({ "eligible": true, "report": "y".repeat(5000) })),
            error: None,
            metadata: ToolCallMetadata {
                agent_id: "agent".into(),
                run_id: "run".into(),
                timestamp: "2026-09-26T10:00:00Z".into(),
                extra: BTreeMap::from([("team".to_string(), json!("ops"))]),
            },
        }
    }

    fn spec() -> KeepSpec {
        KeepSpec {
            args: Keep::Keys(BTreeSet::from(["case_id".into()])),
            result: Keep::Keys(BTreeSet::from(["eligible".into(), "missing".into()])),
            error: Keep::All,
            metadata: Keep::Keys(BTreeSet::new()),
        }
    }

    #[test]
    fn projection_drops_unkept_fields_and_verifies() {
        let full = event();
        let (projected, hash) = project(&full, &spec()).unwrap();

        assert_eq!(hash, event_hash(&full).unwrap());
        assert_eq!(projected.event.args, json!({ "case_id": "case_123" }));
        assert_eq!(projected.event.result, Some(json!({ "eligible": true })));
        assert!(projected.event.metadata.extra.is_empty());
        assert_eq!(verify(&projected, &spec()).unwrap(), hash);
        assert!(serde_json::to_vec(&projected).unwrap().len() < 1_500);
    }

    #[test]
    fn verification_rejects_tampering() {
        let (projected, hash) = project(&event(), &spec()).unwrap();

        let mut changed = projected.clone();
        changed.event.args = json!({ "case_id": "case_999" });
        assert_ne!(verify(&changed, &spec()).ok(), Some(hash));

        let mut dropped = projected.clone();
        dropped.event.result = Some(json!({}));
        assert!(verify(&dropped, &spec()).is_err());

        let mut hidden = projected.clone();
        hidden.shape.result = SectionShape::Keys {
            keys: vec!["report".into()],
        };
        hidden.event.result = Some(json!({}));
        assert_ne!(verify(&hidden, &spec()).ok(), Some(hash));

        let mut forged_step = projected;
        forged_step.event.step = 1;
        assert_ne!(verify(&forged_step, &spec()).ok(), Some(hash));
    }
}
