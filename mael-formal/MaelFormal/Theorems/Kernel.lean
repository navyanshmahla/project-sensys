import MaelFormal.Runtime
import MaelFormal.Theorems.Runtime

namespace MaelFormal

theorem effect_decision_allow_iff (effect : Effect) :
    effectDecision effect = .allow ↔ effect = .allow := by
  cases effect <;> simp [effectDecision]

theorem max_decision_allow_iff (left right : Decision) :
    maxDecision left right = .allow ↔ left = .allow ∧ right = .allow := by
  cases left <;> cases right <;> simp [maxDecision, decisionSeverity]

theorem combine_decisions_allow_iff_all_allow (decisions : List Decision) :
    combineDecisions decisions = .allow ↔
      ∀ decision, decision ∈ decisions -> decision = .allow := by
  induction decisions with
  | nil =>
      simp [combineDecisions]
  | cons decision rest ih =>
      simp [combineDecisions, max_decision_allow_iff, ih]

theorem enforce_allow_implies_each_triggered_policy_decision_allow
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (h : enforce bundle trace event = .allow) :
    ∀ policy, policy ∈ triggeredPolicies bundle event ->
      policyDecision trace event policy = .allow := by
  intro policy hp
  unfold enforce at h
  have hall :=
    (combine_decisions_allow_iff_all_allow
      (triggeredPolicyDecisions bundle trace event)).mp h
  have hdecision :
      policyDecision trace event policy ∈ triggeredPolicyDecisions bundle trace event := by
    unfold triggeredPolicyDecisions
    exact List.mem_map.mpr ⟨policy, hp, rfl⟩
  exact hall (policyDecision trace event policy) hdecision

theorem enforce_allow_implies_no_triggered_policy_failed_with_nonallow_onfail
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (h : enforce bundle trace event = .allow) :
    ∀ policy, policy ∈ triggeredPolicies bundle event ->
      policy.onFail ≠ .allow ->
      satisfiesPolicy trace event policy = true := by
  intro policy hp hfailNotAllow
  have hpolicyDecision :=
    enforce_allow_implies_each_triggered_policy_decision_allow bundle trace event h policy hp
  unfold policyDecision at hpolicyDecision
  cases hpolicy : satisfiesPolicy trace event policy
  · simp [hpolicy] at hpolicyDecision
    have honFailAllow := (effect_decision_allow_iff policy.onFail).mp hpolicyDecision
    contradiction
  · exact rfl

theorem failed_block_policy_prevents_allow
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (policy : PolicyIr)
    (hp : policy ∈ triggeredPolicies bundle event)
    (hfailed : satisfiesPolicy trace event policy = false)
    (hblock : policy.onFail = .block) :
    enforce bundle trace event ≠ .allow := by
  intro hallow
  have hsafe :=
    enforce_allow_implies_no_triggered_policy_failed_with_nonallow_onfail
      bundle trace event hallow policy hp
  have hpass := hsafe (by simp [hblock])
  rw [hfailed] at hpass
  contradiction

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

theorem enforce_is_deterministic
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall) :
    enforce bundle trace event = enforce bundle trace event := by
  rfl

end MaelFormal
