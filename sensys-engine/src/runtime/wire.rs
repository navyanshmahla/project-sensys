use super::projection::ProjectedEvent;
use super::{DecisionCertificateIr, RuntimeContext};
use crate::ir::{CompiledSenSysBundleIr, ToolCallIr};
use serde::{Deserialize, Serialize};

pub const KERNEL_WIRE_VERSION: &str = "sensys.kernel.wire.v1";
pub const KERNEL_SNAPSHOT_VERSION: &str = "sensys.kernel.snapshot.v3";

pub type KernelWireBundle = CompiledSenSysBundleIr;
pub type KernelWireToolCall = ToolCallIr;
pub type KernelWireDecisionCertificate = DecisionCertificateIr;

/// Kernel state snapshot. `entries` are the 32-byte event hashes of the whole
/// run (RFC 9162 tree entries); only retained events are stored, projected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelWireSnapshot {
    pub format: String,
    pub bundle_hash: String,
    pub bundle: KernelWireBundle,
    pub context: RuntimeContext,
    pub root: String,
    #[serde(with = "serde_bytes")]
    pub entries: Vec<u8>,
    #[serde(with = "serde_bytes")]
    pub fingerprints: Vec<u8>,
    /// Last appended event (core fields), fixing the run's ordering state.
    pub tip: Option<WireEvent>,
    pub events: Vec<WireEvent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireEvent {
    pub leaf_index: u64,
    pub projected: ProjectedEvent,
}
