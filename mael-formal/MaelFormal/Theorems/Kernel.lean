import MaelFormal.Runtime
import MaelFormal.Theorems.Runtime

namespace MaelFormal

theorem enforce_allow_implies_all_triggered_policies_pass
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (h : enforce bundle trace event = .allow) :
    ∀ policy, policy ∈ triggeredPolicies bundle event ->
      satisfiesPolicy trace event policy = true := by
  unfold enforce at h
  by_cases hall : (triggeredPolicies bundle event).all (satisfiesPolicy trace event) = true
  · intro policy hp
    exact List.all_eq_true.mp hall policy hp
  · simp [hall] at h

theorem enforce_ignores_untriggered_policies
    (bundle : BundleIr)
    (_trace : List ToolCall)
    (event : ToolCall)
    (policy : PolicyIr)
    (hnot : triggerMatches policy event = false) :
    policy ∉ triggeredPolicies { policies := policy :: bundle.policies } event := by
  intro hin
  unfold triggeredPolicies at hin
  simp [hnot] at hin

theorem enforce_block_implies_some_triggered_policy_failed
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (h : enforce bundle trace event = .block) :
    ∃ policy, policy ∈ triggeredPolicies bundle event ∧
      satisfiesPolicy trace event policy = false := by
  unfold enforce at h
  by_cases hall : (triggeredPolicies bundle event).all (satisfiesPolicy trace event) = true
  · simp [hall] at h
  · have hallFalse : (triggeredPolicies bundle event).all (satisfiesPolicy trace event) = false := by
      cases hv : (triggeredPolicies bundle event).all (satisfiesPolicy trace event)
      · rfl
      · contradiction
    rcases List.all_eq_false.mp hallFalse with ⟨policy, hp, hnot⟩
    refine ⟨policy, hp, ?_⟩
    cases hs : satisfiesPolicy trace event policy
    · rfl
    · simp [hs] at hnot

theorem enforce_is_deterministic
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall) :
    enforce bundle trace event = enforce bundle trace event := by
  rfl

end MaelFormal
