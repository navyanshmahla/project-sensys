mod eval;
mod head;
mod ledger;
mod merkle;
mod plan;
mod projection;
mod rust_kernel;
mod state;
mod wire;

#[cfg(feature = "lean-kernel")]
mod lean_kernel;

pub use head::{HeadSigner, HeadVerification, HeadVerifier, SignedTreeHead, TreeHead};
pub use ledger::{parse_rfc3339_micros, parse_window_micros, Malformed};
pub use merkle::verify_consistency;
pub use projection::{event_hash, EventShape, ProjectedEvent, SectionShape};
pub use rust_kernel::RustKernel;
pub use state::RunState;
pub use wire::*;

#[cfg(feature = "lean-kernel")]
pub use lean_kernel::LeanKernel;

use crate::ir::{CompiledSenSysBundleIr, Quantifier, RuntimeDecision, ToolCallIr};
use crate::value::JsonValue;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionIr {
    Allow,
    Warn,
    RequireHumanApproval,
    Block,
}

impl DecisionIr {
    pub fn severity(self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::Warn => 1,
            Self::RequireHumanApproval => 2,
            Self::Block => 3,
        }
    }

    pub fn max(self, other: Self) -> Self {
        if self.severity() < other.severity() {
            other
        } else {
            self
        }
    }
}

impl From<RuntimeDecision> for DecisionIr {
    fn from(value: RuntimeDecision) -> Self {
        match value {
            RuntimeDecision::Allow => Self::Allow,
            RuntimeDecision::Warn => Self::Warn,
            RuntimeDecision::Block => Self::Block,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyDecisionIr {
    pub policy_id: String,
    pub passed: bool,
    pub decision: DecisionIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelDecision {
    pub decision: DecisionIr,
    pub policy_results: Vec<PolicyDecisionIr>,
    pub certificate: DecisionCertificateIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionCertificateIr {
    pub proposed_tool_call_id: String,
    pub decision: DecisionIr,
    pub mode: DecideMode,
    /// The policy bundle and the exact history (RFC 9162 tree head) decided against.
    pub bundle_hash: String,
    pub tree_size: u64,
    pub root: String,
    pub triggered_policies: Vec<PolicyCertificateIr>,
}

impl DecisionCertificateIr {
    pub fn empty(
        proposed: &ToolCallIr,
        decision: DecisionIr,
        state: &RunState,
        mode: DecideMode,
    ) -> Self {
        Self {
            proposed_tool_call_id: proposed.tool_call_id.clone(),
            decision,
            mode,
            bundle_hash: state.bundle_hash(),
            tree_size: state.tree_size(),
            root: state.root(),
            triggered_policies: Vec::new(),
        }
    }
}

/// Certificate detail. `Fast` reports each requirement's result and at most
/// the deciding witness; `Full` lists every in-scope candidate, all witnesses
/// and failed predicate indexes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecideMode {
    #[default]
    Fast,
    Full,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyCertificateIr {
    pub policy_id: String,
    pub passed: bool,
    pub decision: DecisionIr,
    pub requirements: Vec<RequirementCertificateIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequirementCertificateIr {
    pub requirement_id: String,
    pub quantifier: Quantifier,
    pub passed: bool,
    pub candidate_event_ids: Vec<String>,
    pub witness_event_ids: Vec<String>,
    pub failed_predicate_indexes: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeContext {
    pub env: JsonValue,
}

impl Default for RuntimeContext {
    fn default() -> Self {
        Self {
            env: JsonValue::Null,
        }
    }
}

#[derive(Debug)]
pub enum KernelError {
    ProposedEventCannotBeAppended,
    SnapshotFormat(String),
    UnsupportedScope(String),
    InvalidTimeWindow(String),
    InvalidTimestamp(String),
    Serialization(String),
    PolicyHashMismatch { expected: String, actual: String },
    TraceHashMismatch { expected: String, actual: String },
    NonMonotonicStep { last: u64, got: u64 },
    RunIdMismatch { expected: String, got: String },
    DuplicateToolCallId(String),
    NonMonotonicTimestamp(String),
    InvalidSignedHead,
    UntrustedSnapshot(String),
    LeanKernelUnavailable,
    Ffi(String),
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProposedEventCannotBeAppended => {
                write!(f, "proposed events cannot be appended to runtime trace")
            }
            Self::SnapshotFormat(err) => write!(f, "invalid kernel snapshot: {err}"),
            Self::UnsupportedScope(scope) => write!(f, "unsupported runtime scope `{scope}`"),
            Self::InvalidTimeWindow(window) => write!(f, "invalid time window `{window}`"),
            Self::InvalidTimestamp(timestamp) => write!(f, "invalid timestamp `{timestamp}`"),
            Self::Serialization(err) => write!(f, "runtime serialization failed: {err}"),
            Self::PolicyHashMismatch { expected, actual } => write!(
                f,
                "policy hash mismatch: expected sha256:{expected}, got sha256:{actual}"
            ),
            Self::TraceHashMismatch { expected, actual } => {
                write!(f, "trace hash mismatch: expected {expected}, got {actual}")
            }
            Self::NonMonotonicStep { last, got } => {
                write!(f, "event step {got} must be greater than last step {last}")
            }
            Self::RunIdMismatch { expected, got } => {
                write!(
                    f,
                    "event run_id `{got}` does not match trace run_id `{expected}`"
                )
            }
            Self::DuplicateToolCallId(id) => write!(f, "duplicate tool_call_id `{id}`"),
            Self::NonMonotonicTimestamp(ts) => {
                write!(
                    f,
                    "event timestamp `{ts}` is earlier than the previous event"
                )
            }
            Self::InvalidSignedHead => write!(f, "signed tree head is invalid"),
            Self::UntrustedSnapshot(reason) => write!(f, "untrusted snapshot: {reason}"),
            Self::LeanKernelUnavailable => write!(f, "Lean kernel feature is not linked"),
            Self::Ffi(err) => write!(f, "Lean kernel FFI failed: {err}"),
        }
    }
}

impl std::error::Error for KernelError {}

pub trait SenSysKernel {
    fn new(bundle: &CompiledSenSysBundleIr) -> Result<Self, KernelError>
    where
        Self: Sized;

    /// Imports a snapshot, verifying every retained field against the Merkle log.
    fn import_snapshot(bytes: &[u8]) -> Result<Self, KernelError>
    where
        Self: Sized;

    /// Imports a snapshot and checks it against a trusted signed head.
    fn import_snapshot_trusted(
        bytes: &[u8],
        trusted: &SignedTreeHead,
        verifier: &dyn HeadVerifier,
    ) -> Result<(Self, HeadVerification), KernelError>
    where
        Self: Sized;

    fn export_snapshot(&self) -> Result<Vec<u8>, KernelError>;

    fn state(&self) -> &RunState;

    /// RFC 9162 head over every appended event.
    fn tree_head(&self) -> TreeHead {
        self.state().tree_head()
    }

    /// Exports a snapshot with a signed head that authenticates it.
    fn export_checkpoint(
        &self,
        signer: &dyn HeadSigner,
    ) -> Result<(Vec<u8>, SignedTreeHead), KernelError> {
        use sha2::{Digest, Sha256};
        let bytes = self.export_snapshot()?;
        let digest = hex::encode(Sha256::digest(&bytes));
        let head = SignedTreeHead::sign(self.tree_head(), Some(digest), signer)?;
        Ok((bytes, head))
    }

    fn append_event(&mut self, event: &ToolCallIr) -> Result<(), KernelError>;

    fn decide(&mut self, proposed: &ToolCallIr) -> Result<KernelDecision, KernelError> {
        self.decide_with(proposed, DecideMode::Fast)
    }

    fn decide_with(
        &mut self,
        proposed: &ToolCallIr,
        mode: DecideMode,
    ) -> Result<KernelDecision, KernelError>;
}
