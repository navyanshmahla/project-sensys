use super::{DecisionIr, KernelDecision, KernelError, MaelKernel};
use crate::artifact::to_canonical_cbor_value;
use crate::ir::{CompiledMaelBundleIr, ToolCallIr};

#[derive(Debug)]
pub struct LeanKernel {
    handle: u64,
}

impl MaelKernel for LeanKernel {
    fn new(bundle: &CompiledMaelBundleIr) -> Result<Self, KernelError> {
        let bytes = to_canonical_cbor_value(bundle)
            .map_err(|err| KernelError::Serialization(err.to_string()))?;
        let mut handle = 0;

        // The Lean runtime/library must be linked by the final native package.
        unsafe {
            status(mael_kernel_global_init())?;
            status(mael_kernel_new(
                bytes.as_ptr(),
                bytes.len(),
                &mut handle as *mut u64,
            ))?;
        }

        Ok(Self { handle })
    }

    fn append_event(&mut self, event: &ToolCallIr) -> Result<(), KernelError> {
        let bytes = to_canonical_cbor_value(event)
            .map_err(|err| KernelError::Serialization(err.to_string()))?;

        unsafe {
            status(mael_kernel_append_event(
                self.handle,
                bytes.as_ptr(),
                bytes.len(),
            ))
        }
    }

    fn decide(&mut self, proposed: &ToolCallIr) -> Result<KernelDecision, KernelError> {
        let bytes = to_canonical_cbor_value(proposed)
            .map_err(|err| KernelError::Serialization(err.to_string()))?;
        let mut decision = 3;

        unsafe {
            status(mael_kernel_decide(
                self.handle,
                bytes.as_ptr(),
                bytes.len(),
                &mut decision as *mut u8,
            ))?;
        }

        Ok(KernelDecision {
            decision: decision_code(decision)?,
            policy_results: Vec::new(),
        })
    }
}

impl Drop for LeanKernel {
    fn drop(&mut self) {
        unsafe {
            mael_kernel_free(self.handle);
        }
    }
}

fn status(code: u8) -> Result<(), KernelError> {
    match code {
        0 => Ok(()),
        1 => Err(KernelError::LeanKernelUnavailable),
        code => Err(KernelError::Ffi(format!("status code {code}"))),
    }
}

fn decision_code(code: u8) -> Result<DecisionIr, KernelError> {
    match code {
        0 => Ok(DecisionIr::Allow),
        1 => Ok(DecisionIr::Warn),
        2 => Ok(DecisionIr::RequireHumanApproval),
        3 => Ok(DecisionIr::Block),
        code => Err(KernelError::Ffi(format!("decision code {code}"))),
    }
}

extern "C" {
    fn mael_kernel_global_init() -> u8;

    fn mael_kernel_new(policy_cbor: *const u8, policy_len: usize, out_handle: *mut u64) -> u8;

    fn mael_kernel_append_event(handle: u64, event_cbor: *const u8, event_len: usize) -> u8;

    fn mael_kernel_decide(
        handle: u64,
        proposed_event_cbor: *const u8,
        event_len: usize,
        out_decision: *mut u8,
    ) -> u8;

    fn mael_kernel_free(handle: u64);
}
