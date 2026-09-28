use crate::ir::CompiledMaelBundleIr;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Debug)]
pub enum ArtifactError {
    Json(serde_json::Error),
    Cbor(cbor2::ser::Error),
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(err) => write!(f, "JSON artifact serialization failed: {err}"),
            Self::Cbor(err) => write!(f, "CBOR artifact serialization failed: {err}"),
        }
    }
}

impl std::error::Error for ArtifactError {}

impl From<serde_json::Error> for ArtifactError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

impl From<cbor2::ser::Error> for ArtifactError {
    fn from(value: cbor2::ser::Error) -> Self {
        Self::Cbor(value)
    }
}

pub fn to_debug_json(bundle: &CompiledMaelBundleIr) -> Result<Vec<u8>, ArtifactError> {
    let mut bytes = serde_json::to_vec_pretty(bundle)?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub fn to_canonical_cbor(bundle: &CompiledMaelBundleIr) -> Result<Vec<u8>, ArtifactError> {
    Ok(cbor2::ser::to_canonical_vec(bundle)?)
}

pub fn to_canonical_cbor_value<T: Serialize>(value: &T) -> Result<Vec<u8>, ArtifactError> {
    Ok(cbor2::ser::to_canonical_vec(value)?)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{
        AgentRegistryIr, CompiledMaelBundleIr, FieldSchemaIr, PolicyBundleIr, RuntimeDefaultsIr,
        SchemaTypeIr, ToolRegistryIr,
    };
    use serde_json::Value;

    fn bundle() -> CompiledMaelBundleIr {
        CompiledMaelBundleIr {
            tool_registry: ToolRegistryIr {
                tools: vec![crate::ir::ToolSchemaIr {
                    name: "send_refund".to_string(),
                    args: vec![FieldSchemaIr {
                        name: "case_id".to_string(),
                        ty: SchemaTypeIr::String,
                        optional: false,
                    }],
                    result: vec![],
                }],
            },
            env_schema: None,
            agent_registry: AgentRegistryIr { agent_ids: vec![] },
            runtime_defaults: RuntimeDefaultsIr::default(),
            policy_bundle: PolicyBundleIr {
                policy_bundle_id: "bundle".to_string(),
                version: "0.1.0".to_string(),
                environment_id: "env".to_string(),
                policies: vec![],
            },
        }
    }

    #[test]
    fn serializes_json_artifact() {
        let bytes = to_debug_json(&bundle()).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(value["policy_bundle"]["policy_bundle_id"], "bundle");
    }

    #[test]
    fn schema_fields_serialize_type_key_not_ty() {
        let bytes = to_debug_json(&bundle()).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        let field = &value["tool_registry"]["tools"][0]["args"][0];

        assert!(field.get("type").is_some());
        assert!(field.get("ty").is_none());
    }

    #[test]
    fn canonical_cbor_is_deterministic() {
        let first = to_canonical_cbor(&bundle()).unwrap();
        let second = to_canonical_cbor(&bundle()).unwrap();

        assert_eq!(first, second);
    }

    #[test]
    fn canonical_cbor_round_trips() {
        let bytes = to_canonical_cbor(&bundle()).unwrap();
        let decoded: CompiledMaelBundleIr = cbor2::de::from_slice(&bytes).unwrap();

        assert_eq!(decoded, bundle());
    }

    #[test]
    fn sha256_hex_is_stable_for_same_bytes() {
        let bytes = b"mael";

        assert_eq!(sha256_hex(bytes), sha256_hex(bytes));
        assert_eq!(sha256_hex(bytes).len(), 64);
    }
}
