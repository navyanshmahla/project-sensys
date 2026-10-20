use super::eval::decide;
use super::head::{HeadVerification, HeadVerifier, SignedTreeHead};
use super::plan::CompiledPlan;
use super::state::RunState;
use super::{DecideMode, KernelDecision, KernelError, SenSysKernel, RuntimeContext};
use crate::ir::{CompiledSenSysBundleIr, ToolCallIr};
use std::sync::Arc;

/// Production kernel: compiled plan, projected and indexed run state.
#[derive(Debug, Clone)]
pub struct RustKernel {
    state: RunState,
    context: RuntimeContext,
}

impl RustKernel {
    pub fn new_with_context(
        bundle: &CompiledSenSysBundleIr,
        context: RuntimeContext,
    ) -> Result<Self, KernelError> {
        let plan = Arc::new(CompiledPlan::build(bundle)?);
        Ok(Self {
            state: RunState::new(plan),
            context,
        })
    }
}

impl SenSysKernel for RustKernel {
    fn new(bundle: &CompiledSenSysBundleIr) -> Result<Self, KernelError> {
        Self::new_with_context(bundle, RuntimeContext::default())
    }

    fn import_snapshot(bytes: &[u8]) -> Result<Self, KernelError> {
        let (state, context) = RunState::import(bytes)?;
        Ok(Self { state, context })
    }

    fn import_snapshot_trusted(
        bytes: &[u8],
        trusted: &SignedTreeHead,
        verifier: &dyn HeadVerifier,
    ) -> Result<(Self, HeadVerification), KernelError> {
        let (state, context, verification) = RunState::import_trusted(bytes, trusted, verifier)?;
        Ok((Self { state, context }, verification))
    }

    fn export_snapshot(&self) -> Result<Vec<u8>, KernelError> {
        self.state.export(&self.context)
    }

    fn state(&self) -> &RunState {
        &self.state
    }

    fn append_event(&mut self, event: &ToolCallIr) -> Result<(), KernelError> {
        self.state.append(event)
    }

    fn decide_with(
        &mut self,
        proposed: &ToolCallIr,
        mode: DecideMode,
    ) -> Result<KernelDecision, KernelError> {
        Ok(decide(&mut self.state, &self.context.env, proposed, mode))
    }
}
