use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type JsonValue = serde_json::Value;
pub type ExtraFields = BTreeMap<String, JsonValue>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OperandIr {
    Path {
        path: String,
    },
    Const {
        #[serde(rename = "const")]
        const_value: JsonValue,
    },
}

impl OperandIr {
    pub fn path(path: impl Into<String>) -> Self {
        Self::Path { path: path.into() }
    }

    pub fn constant(value: JsonValue) -> Self {
        Self::Const { const_value: value }
    }
}
