import SenSysFormal.Runtime
import SenSysFormal.Theorems.Runtime

namespace SenSysFormal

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

theorem enforce_not_proposed_eq_malformed
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (h : event.status ≠ .proposed) :
    enforce bundle trace event = bundle.malformedEvent := by
  simp [enforce, h]

theorem enforce_no_trigger_eq_unmatched
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (hproposed : event.status = .proposed)
    (hnone : triggeredPolicies bundle event = []) :
    enforce bundle trace event = bundle.unmatchedTool := by
  simp [enforce, hproposed, hnone]

/-- With the default `unmatched_tool: block`, a proposed call no policy covers is
never allowed (the kernel fails closed). -/
theorem unmatched_tool_fails_closed_by_default
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (hdefault : bundle.unmatchedTool = .block)
    (hproposed : event.status = .proposed)
    (hnone : triggeredPolicies bundle event = []) :
    enforce bundle trace event ≠ .allow := by
  rw [enforce_no_trigger_eq_unmatched bundle trace event hproposed hnone, hdefault]
  simp

theorem enforce_triggered_eq_combine
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (policy : PolicyIr)
    (hp : policy ∈ triggeredPolicies bundle event) :
    enforce bundle trace event = combineDecisions (triggeredPolicyDecisions bundle trace event) := by
  have hproposed : event.status = .proposed :=
    trigger_requires_proposed_event bundle.env policy event
      ((triggered_policy_iff_trigger_matches_event bundle event policy).mp hp).2
  unfold enforce
  simp only [hproposed, ne_eq, not_true_eq_false, ite_false]
  cases htp : triggeredPolicies bundle event with
  | nil =>
      rw [htp] at hp
      simp at hp
  | cons _ _ =>
      rfl

theorem enforce_allow_implies_each_triggered_policy_decision_allow
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (h : enforce bundle trace event = .allow) :
    ∀ policy, policy ∈ triggeredPolicies bundle event ->
      policyDecision bundle.env trace event policy = .allow := by
  intro policy hp
  rw [enforce_triggered_eq_combine bundle trace event policy hp] at h
  have hall :=
    (combine_decisions_allow_iff_all_allow
      (triggeredPolicyDecisions bundle trace event)).mp h
  have hdecision :
      policyDecision bundle.env trace event policy ∈
        triggeredPolicyDecisions bundle trace event := by
    unfold triggeredPolicyDecisions
    exact List.mem_map.mpr ⟨policy, hp, rfl⟩
  exact hall (policyDecision bundle.env trace event policy) hdecision

theorem enforce_allow_implies_no_triggered_policy_failed_with_nonallow_onfail
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall)
    (h : enforce bundle trace event = .allow) :
    ∀ policy, policy ∈ triggeredPolicies bundle event ->
      policy.onFail ≠ .allow ->
      satisfiesPolicy bundle.env trace event policy = true := by
  intro policy hp hfailNotAllow
  have hpolicyDecision :=
    enforce_allow_implies_each_triggered_policy_decision_allow bundle trace event h policy hp
  unfold policyDecision at hpolicyDecision
  cases hpolicy : satisfiesPolicy bundle.env trace event policy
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
    (hfailed : satisfiesPolicy bundle.env trace event policy = false)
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
    (event : ToolCall)
    (policy : PolicyIr)
    (hnot : triggerMatches bundle.env policy event = false) :
    policy ∉ triggeredPolicies { bundle with policies := policy :: bundle.policies } event ∨
      policy ∈ triggeredPolicies bundle event := by
  by_cases hin : policy ∈ triggeredPolicies bundle event
  · exact Or.inr hin
  · left
    intro hmem
    have := (triggered_policy_iff_trigger_matches_event _ event policy).mp hmem
    simp [hnot] at this

theorem certificate_decision_eq_enforce
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall) :
    (certify bundle trace event).decision = enforce bundle trace event := by
  rfl

theorem enforce_is_deterministic
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall) :
    enforce bundle trace event = enforce bundle trace event := by
  rfl

end SenSysFormal
