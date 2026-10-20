use super::head::{HeadVerification, HeadVerifier, SignedTreeHead};
use super::ledger::parse_window_micros;
use super::plan::CompiledPlan;
use super::state::RunState;
use super::{
    DecideMode, DecisionCertificateIr, DecisionIr, KernelDecision, KernelError, SenSysKernel,
    PolicyCertificateIr, PolicyDecisionIr, RuntimeContext,
};
use crate::artifact::sha256_hex;
use crate::ir::{CompiledSenSysBundleIr, ToolCallIr};
use crate::value::JsonValue;
use serde::Deserialize;
use std::sync::Arc;

/// Kernel whose decisions come from the verified Lean model. It is the
/// reference oracle: Lean evaluates every appended event in full, while the
/// shared `RunState` handles ordering, the Merkle log and snapshots.
///
/// Different `LeanKernel`s run in parallel; one kernel is used by one thread at
/// a time (`&mut self`).
#[derive(Debug)]
pub struct LeanKernel {
    handle: u64,
    state: RunState,
    context: RuntimeContext,
}

#[derive(Deserialize)]
struct LeanCertificate {
    decision: DecisionIr,
    policies: Vec<PolicyCertificateIr>,
}

impl LeanKernel {
    pub fn new_verified(policy_cbor: &[u8], expected_sha256: &str) -> Result<Self, KernelError> {
        let expected_sha256 = expected_sha256
            .strip_prefix("sha256:")
            .unwrap_or(expected_sha256);
        let actual = sha256_hex(policy_cbor);
        if actual != expected_sha256 {
            return Err(KernelError::PolicyHashMismatch {
                expected: expected_sha256.to_string(),
                actual,
            });
        }

        let bundle: CompiledSenSysBundleIr = cbor2::de::from_slice(policy_cbor)
            .map_err(|err| KernelError::Serialization(err.to_string()))?;
        Self::new(&bundle)
    }

    pub fn new_with_context(
        bundle: &CompiledSenSysBundleIr,
        context: RuntimeContext,
    ) -> Result<Self, KernelError> {
        let plan = Arc::new(CompiledPlan::build(bundle)?);
        Self::from_state(RunState::new(plan), context)
    }

    fn from_state(state: RunState, context: RuntimeContext) -> Result<Self, KernelError> {
        let input = serde_json::json!({
            "bundle": lean_bundle_json(state.bundle())?,
            "env": context.env,
        });
        let bytes = serde_json::to_vec(&input)
            .map_err(|err| KernelError::Serialization(err.to_string()))?;
        let mut handle = 0;
        unsafe {
            status(sensys_kernel_global_init())?;
            status(sensys_kernel_new(
                bytes.as_ptr(),
                bytes.len(),
                &mut handle as *mut u64,
            ))?;
        }
        let kernel = Self {
            handle,
            state,
            context,
        };
        // After an import, Lean receives the retained (projected) events, which
        // carry every field a requirement can read.
        for stored in kernel.state.retained_events() {
            kernel.push_to_lean(stored.event(), stored.ts)?;
        }
        Ok(kernel)
    }

    fn push_to_lean(&self, event: &ToolCallIr, ts_micros: i64) -> Result<(), KernelError> {
        let bytes = lean_event_json(event, ts_micros)?;
        unsafe {
            status(sensys_kernel_append_event(
                self.handle,
                bytes.as_ptr(),
                bytes.len(),
            ))
        }
    }

    fn empty(
        &self,
        proposed: &ToolCallIr,
        decision: DecisionIr,
        mode: DecideMode,
    ) -> KernelDecision {
        KernelDecision {
            decision,
            policy_results: Vec::new(),
            certificate: DecisionCertificateIr::empty(proposed, decision, &self.state, mode),
        }
    }
}

impl SenSysKernel for LeanKernel {
    fn new(bundle: &CompiledSenSysBundleIr) -> Result<Self, KernelError> {
        Self::new_with_context(bundle, RuntimeContext::default())
    }

    fn import_snapshot(bytes: &[u8]) -> Result<Self, KernelError> {
        let (state, context) = RunState::import(bytes)?;
        Self::from_state(state, context)
    }

    fn import_snapshot_trusted(
        bytes: &[u8],
        trusted: &SignedTreeHead,
        verifier: &dyn HeadVerifier,
    ) -> Result<(Self, HeadVerification), KernelError> {
        let (state, context, verification) = RunState::import_trusted(bytes, trusted, verifier)?;
        Ok((Self::from_state(state, context)?, verification))
    }

    fn export_snapshot(&self) -> Result<Vec<u8>, KernelError> {
        self.state.export(&self.context)
    }

    fn state(&self) -> &RunState {
        &self.state
    }

    fn append_event(&mut self, event: &ToolCallIr) -> Result<(), KernelError> {
        let ts_micros = self.state.check_append(event)?;
        self.push_to_lean(event, ts_micros)?;
        self.state.append(event)
    }

    /// Lean always produces full certificates; `mode` is recorded as `Full`.
    fn decide_with(
        &mut self,
        proposed: &ToolCallIr,
        _mode: DecideMode,
    ) -> Result<KernelDecision, KernelError> {
        let mode = DecideMode::Full;
        let Ok(ts_micros) = self.state.check_proposed(proposed) else {
            return Ok(self.empty(proposed, self.state.plan.malformed_event, mode));
        };
        let bytes = lean_event_json(proposed, ts_micros)?;
        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len = 0;

        let certificate_json = unsafe {
            status(sensys_kernel_decide(
                self.handle,
                bytes.as_ptr(),
                bytes.len(),
                &mut out_ptr as *mut *mut u8,
                &mut out_len as *mut usize,
            ))?;
            if out_ptr.is_null() {
                return Err(KernelError::Ffi("certificate pointer was null".into()));
            }
            let json = std::slice::from_raw_parts(out_ptr, out_len).to_vec();
            sensys_kernel_free_bytes(out_ptr, out_len);
            json
        };

        let certificate: LeanCertificate = serde_json::from_slice(&certificate_json)
            .map_err(|err| KernelError::Ffi(format!("invalid Lean certificate: {err}")))?;
        let policy_results = certificate
            .policies
            .iter()
            .map(|policy| PolicyDecisionIr {
                policy_id: policy.policy_id.clone(),
                passed: policy.passed,
                decision: policy.decision,
            })
            .collect();

        let mut decision = self.empty(proposed, certificate.decision, mode);
        decision.policy_results = policy_results;
        decision.certificate.triggered_policies = certificate.policies;
        Ok(decision)
    }
}

impl Drop for LeanKernel {
    fn drop(&mut self) {
        unsafe {
            sensys_kernel_free(self.handle);
        }
    }
}

/// Bundle JSON for Lean, with each `within_time` window pre-parsed into
/// `window_micros` so Lean never parses time literals.
fn lean_bundle_json(bundle: &CompiledSenSysBundleIr) -> Result<JsonValue, KernelError> {
    let mut json =
        serde_json::to_value(bundle).map_err(|err| KernelError::Serialization(err.to_string()))?;
    let policies = json
        .pointer_mut("/policy_bundle/policies")
        .and_then(JsonValue::as_array_mut)
        .into_iter()
        .flatten();
    for policy in policies {
        let requirements = policy
            .get_mut("requirements")
            .and_then(JsonValue::as_array_mut)
            .into_iter()
            .flatten();
        for requirement in requirements {
            let Some(scope) = requirement
                .get_mut("scope")
                .and_then(JsonValue::as_object_mut)
            else {
                continue;
            };
            if scope.get("relation").and_then(JsonValue::as_str) != Some("within_time") {
                continue;
            }
            let window = scope
                .get("window")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            let micros = parse_window_micros(window)
                .ok_or_else(|| KernelError::InvalidTimeWindow(window.to_string()))?;
            scope.insert("window_micros".into(), micros.into());
        }
    }
    Ok(json)
}

fn lean_event_json(event: &ToolCallIr, ts_micros: i64) -> Result<Vec<u8>, KernelError> {
    let mut json =
        serde_json::to_value(event).map_err(|err| KernelError::Serialization(err.to_string()))?;
    if let Some(object) = json.as_object_mut() {
        object.insert("ts_micros".into(), ts_micros.into());
    }
    serde_json::to_vec(&json).map_err(|err| KernelError::Serialization(err.to_string()))
}

fn status(code: u8) -> Result<(), KernelError> {
    match code {
        0 => Ok(()),
        1 => Err(KernelError::LeanKernelUnavailable),
        code => Err(KernelError::Ffi(format!("status code {code}"))),
    }
}

extern "C" {
    fn sensys_kernel_global_init() -> u8;

    fn sensys_kernel_new(input_json: *const u8, input_len: usize, out_handle: *mut u64) -> u8;

    fn sensys_kernel_append_event(handle: u64, event_json: *const u8, event_len: usize) -> u8;

    fn sensys_kernel_decide(
        handle: u64,
        proposed_event_json: *const u8,
        event_len: usize,
        out_certificate_json: *mut *mut u8,
        out_certificate_len: *mut usize,
    ) -> u8;

    fn sensys_kernel_free(handle: u64);

    fn sensys_kernel_free_bytes(ptr: *mut u8, len: usize);
}
