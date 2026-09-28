import MaelFormal.Stateful
import MaelFormal.Theorems.Kernel

namespace MaelFormal

theorem new_state_trace_empty (bundle : BundleIr) :
    (newState bundle).trace = [] := by
  rfl

theorem append_event_extends_trace (state : KernelState) (event : ToolCall) :
    (appendEvent state event).trace = state.trace ++ [event] := by
  rfl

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
  rfl

theorem stateful_allow_implies_no_triggered_policy_failed_with_nonallow_onfail
    (state : KernelState)
    (event : ToolCall)
    (h : decideState state event = .allow) :
    ∀ policy, policy ∈ triggeredPolicies state.bundle event ->
      policy.onFail ≠ .allow ->
      satisfiesPolicy state.trace event policy = true := by
  exact enforce_allow_implies_no_triggered_policy_failed_with_nonallow_onfail
    state.bundle state.trace event h

end MaelFormal
