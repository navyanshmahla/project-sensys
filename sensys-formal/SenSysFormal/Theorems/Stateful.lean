import SenSysFormal.Stateful
import SenSysFormal.Theorems.Kernel

namespace SenSysFormal

theorem new_state_trace_empty (bundle : BundleIr) :
    (newState bundle).trace = [] := by
  rfl

theorem append_event_extends_trace (state : KernelState) (event : ToolCall) :
    (appendEvent state event).trace = state.trace ++ [event] := by
  simp [appendEvent, KernelState.trace]

theorem append_event_preserves_bundle (state : KernelState) (event : ToolCall) :
    (appendEvent state event).bundle = state.bundle := by
  rfl

theorem decide_state_uses_state_trace (state : KernelState) (event : ToolCall) :
    decideState state event = enforce state.bundle state.trace event := by
  rfl

theorem decide_after_append_uses_appended_trace
    (state : KernelState)
    (appended proposed : ToolCall) :
    decideState (appendEvent state appended) proposed =
      enforce state.bundle (state.trace ++ [appended]) proposed := by
  simp [decideState, appendEvent, importSnapshot, exportSnapshot, KernelState.trace]

theorem export_import_snapshot_preserves_bundle (state : KernelState) :
    (importSnapshot (exportSnapshot state)).bundle = state.bundle := by
  rfl

theorem export_import_snapshot_preserves_trace (state : KernelState) :
    (importSnapshot (exportSnapshot state)).trace = state.trace := by
  simp [decideState, appendEvent, importSnapshot, exportSnapshot, KernelState.trace]

theorem decide_after_snapshot_roundtrip_is_same
    (state : KernelState)
    (event : ToolCall) :
    decideState (importSnapshot (exportSnapshot state)) event =
      decideState state event := by
  simp [decideState, appendEvent, importSnapshot, exportSnapshot, KernelState.trace]

theorem append_after_snapshot_roundtrip_uses_accumulated_trace
    (state : KernelState)
    (appended proposed : ToolCall) :
    decideState (appendEvent (importSnapshot (exportSnapshot state)) appended) proposed =
      enforce state.bundle (state.trace ++ [appended]) proposed := by
  simp [decideState, appendEvent, importSnapshot, exportSnapshot, KernelState.trace]

theorem stateful_allow_implies_no_triggered_policy_failed_with_nonallow_onfail
    (state : KernelState)
    (event : ToolCall)
    (h : decideState state event = .allow) :
    ∀ policy, policy ∈ triggeredPolicies state.bundle event ->
      policy.onFail ≠ .allow ->
      satisfiesPolicy state.bundle.env state.trace event policy = true := by
  exact enforce_allow_implies_no_triggered_policy_failed_with_nonallow_onfail
    state.bundle state.trace event h

end SenSysFormal
