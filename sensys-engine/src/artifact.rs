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

pub fn to_debug_json<T: Serialize>(bundle: &T) -> Result<Vec<u8>, ArtifactError> {
    let mut bytes = serde_json::to_vec_pretty(bundle)?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub fn to_canonical_cbor<T: Serialize>(bundle: &T) -> Result<Vec<u8>, ArtifactError> {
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
    use crate::core_ir::ir::CoreProgram;
    use crate::frontend::compile_sensys_core;
    use crate::LoweringContext;
    use serde_json::Value;

    fn program() -> CoreProgram {
        compile_sensys_core(
            "SENSYS 1 TOOL send_refund { ARGS { case_id: string } RESULT {} }",
            LoweringContext {
                policy_bundle_id: "bundle".to_string(),
                version: "0.1.0".to_string(),
                environment_id: "env".to_string(),
            },
        )
        .unwrap()
    }

    #[test]
    fn serializes_json_artifact() {
        let bytes = to_debug_json(&program()).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(value["id"], "bundle");
    }

    #[test]
    fn schema_fields_serialize_type_key_not_ty() {
        let bytes = to_debug_json(&program()).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        let field = &value["event_kinds"][0]["variants"][0]["fields"][0];

        assert_eq!(field["name"], "args");
        assert!(field.get("type").is_some());
        assert!(field.get("ty").is_none());
    }

    #[test]
    fn canonical_cbor_is_deterministic() {
        let first = to_canonical_cbor(&program()).unwrap();
        let second = to_canonical_cbor(&program()).unwrap();

        assert_eq!(first, second);
    }

    #[test]
    fn canonical_cbor_round_trips() {
        let bytes = to_canonical_cbor(&program()).unwrap();
        let decoded: CoreProgram = cbor2::de::from_slice(&bytes).unwrap();

        assert_eq!(decoded, program());
    }

    #[test]
    fn sha256_hex_is_stable_for_same_bytes() {
        let bytes = b"sensys";

        assert_eq!(sha256_hex(bytes), sha256_hex(bytes));
        assert_eq!(sha256_hex(bytes).len(), 64);
    }
}
