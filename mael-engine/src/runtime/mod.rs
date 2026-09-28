mod rust_kernel;

#[cfg(feature = "lean-kernel")]
mod lean_kernel;

pub use rust_kernel::RustKernel;

#[cfg(feature = "lean-kernel")]
pub use lean_kernel::LeanKernel;

use crate::ir::{CompiledMaelBundleIr, RuntimeDecision, ToolCallIr};
use crate::value::JsonValue;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq)]
pub struct PolicyDecisionIr {
    pub policy_id: String,
    pub passed: bool,
    pub decision: DecisionIr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KernelDecision {
    pub decision: DecisionIr,
    pub policy_results: Vec<PolicyDecisionIr>,
}

#[derive(Debug, Clone, PartialEq)]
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
    UnsupportedScope(String),
    InvalidTimeWindow(String),
    InvalidTimestamp(String),
    Serialization(String),
    LeanKernelUnavailable,
    Ffi(String),
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProposedEventCannotBeAppended => {
                write!(f, "proposed events cannot be appended to runtime trace")
            }
            Self::UnsupportedScope(scope) => write!(f, "unsupported runtime scope `{scope}`"),
            Self::InvalidTimeWindow(window) => write!(f, "invalid time window `{window}`"),
            Self::InvalidTimestamp(timestamp) => write!(f, "invalid timestamp `{timestamp}`"),
            Self::Serialization(err) => write!(f, "runtime serialization failed: {err}"),
            Self::LeanKernelUnavailable => write!(f, "Lean kernel feature is not linked"),
            Self::Ffi(err) => write!(f, "Lean kernel FFI failed: {err}"),
        }
    }
}

impl std::error::Error for KernelError {}

pub trait MaelKernel {
    fn new(bundle: &CompiledMaelBundleIr) -> Result<Self, KernelError>
    where
        Self: Sized;

    fn append_event(&mut self, event: &ToolCallIr) -> Result<(), KernelError>;

    fn decide(&mut self, proposed: &ToolCallIr) -> Result<KernelDecision, KernelError>;
}
