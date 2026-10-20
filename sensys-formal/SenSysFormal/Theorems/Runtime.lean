import SenSysFormal.Runtime

namespace SenSysFormal

theorem triggered_policy_iff_trigger_matches_event (bundle : BundleIr) (event : ToolCall) (policy : PolicyIr) :
    policy ∈ triggeredPolicies bundle event ↔
      policy ∈ bundle.policies ∧ triggerMatches bundle.env policy event := by
  unfold triggeredPolicies
  simp

theorem trigger_requires_proposed_event (env : Val) (policy : PolicyIr) (event : ToolCall)
    (h : triggerMatches env policy event = true) :
    event.status = .proposed := by
  unfold triggerMatches at h
  simp only [Bool.and_eq_true, decide_eq_true_eq] at h
  exact h.1.1.2

theorem trigger_requires_all_trigger_predicates (env : Val) (policy : PolicyIr) (event : ToolCall)
    (h : triggerMatches env policy event = true) :
    ∀ predicate, predicate ∈ policy.trigger.predicates ->
      evalPredicate env event none predicate = true := by
  unfold triggerMatches at h
  simp only [Bool.and_eq_true] at h
  exact List.all_eq_true.mp h.2

theorem candidate_matches_pattern_iff_tool_status_match
    (requirement : RequirementIr)
    (candidate : ToolCall) :
    patternMatches requirement candidate = true ↔
      requirement.patternTool = candidate.tool ∧ requirement.patternStatus = candidate.status := by
  unfold patternMatches
  simp

theorem scope_before_sound (candidate event : ToolCall) :
    scopeMatches .before candidate event = true ↔ candidate.step < event.step := by
  unfold scopeMatches
  simp

theorem scope_within_steps_sound (window : Nat) (candidate event : ToolCall) :
    scopeMatches (.withinSteps window) candidate event = true ↔
      candidate.step < event.step ∧ event.step - candidate.step ≤ window := by
  unfold scopeMatches
  simp

theorem scope_within_time_sound (window : Int) (candidate event : ToolCall) :
    scopeMatches (.withinTime window) candidate event = true ↔
      candidate.step < event.step ∧
        candidate.tsMicros ≤ event.tsMicros ∧
        event.tsMicros - candidate.tsMicros ≤ window := by
  unfold scopeMatches
  simp [and_assoc]

theorem every_scope_is_strictly_before (scope : ScopeIr) (candidate event : ToolCall)
    (h : scopeMatches scope candidate event = true) :
    candidate.step < event.step := by
  cases scope <;> simp [scopeMatches] at h
  · exact h
  · exact h.1
  · exact h.1.1

theorem agent_filter_none_sound (requirement : RequirementIr) (candidate : ToolCall)
    (h : requirement.agentIds = none) :
    agentMatches requirement candidate = true := by
  unfold agentMatches
  simp [h]

theorem agent_filter_some_sound (requirement : RequirementIr) (candidate : ToolCall) (agents : List String)
    (h : requirement.agentIds = some agents)
    (hmatches : agentMatches requirement candidate = true) :
    candidate.agentId ∈ agents := by
  unfold agentMatches at hmatches
  simp [h] at hmatches
  rcases List.any_eq_true.mp hmatches with ⟨agent, hagent, heq⟩
  simp at heq
  simpa [heq] using hagent

theorem predicate_eq_sound (env : Val) (event : ToolCall) (candidate : Option ToolCall)
    (left right : OperandIr) :
    evalPredicate env event candidate { left := left, op := .eq, right := some right } = true ↔
      ∃ leftVal rightVal,
        evalOperand env event candidate left = some leftVal ∧
        evalOperand env event candidate right = some rightVal ∧
        valEq leftVal rightVal = true := by
  unfold evalPredicate
  cases hl : evalOperand env event candidate left with
  | none =>
      simp
  | some leftVal =>
      cases hr : evalOperand env event candidate right with
      | none =>
          simp [hr]
      | some rightVal =>
          simp [hr]

theorem predicate_exists_sound (env : Val) (event : ToolCall) (candidate : Option ToolCall)
    (path : String) :
    evalPredicate env event candidate { left := .path path, op := .exists, right := none } = true ↔
      (resolveRuntimePath env event candidate path).isSome := by
  unfold evalPredicate
  cases h : resolveRuntimePath env event candidate path <;> simp [h]

theorem predicate_not_exists_sound (env : Val) (event : ToolCall) (candidate : Option ToolCall)
    (path : String) :
    evalPredicate env event candidate { left := .path path, op := .notExists, right := none } = true ↔
      (resolveRuntimePath env event candidate path).isNone := by
  unfold evalPredicate
  cases h : resolveRuntimePath env event candidate path <;> simp [h]

/-- Decimal comparison is exact: `lm·10^-le > rm·10^-re` via cross-multiplication. -/
theorem predicate_gt_sound (lm rm : Int) (le re : Nat) :
    valGt (.num lm le) (.num rm re) = true ↔
      rm * (10 ^ le : Nat) < lm * (10 ^ re : Nat) := by
  simp only [valGt, numLt, numScaled]
  exact ⟨of_decide_eq_true, decide_eq_true⟩

theorem predicate_gte_sound (lm rm : Int) (le re : Nat) :
    valGte (.num lm le) (.num rm re) = true ↔
      rm * (10 ^ le : Nat) ≤ lm * (10 ^ re : Nat) := by
  simp only [valGte, numLt, numScaled, Bool.not_eq_true']
  exact ⟨fun h => Int.not_lt.mp (of_decide_eq_false h), fun h => decide_eq_false (Int.not_lt.mpr h)⟩

theorem predicate_lt_sound (lm rm : Int) (le re : Nat) :
    valLt (.num lm le) (.num rm re) = true ↔
      lm * (10 ^ re : Nat) < rm * (10 ^ le : Nat) := by
  simp only [valLt, numLt, numScaled]
  exact ⟨of_decide_eq_true, decide_eq_true⟩

theorem predicate_lte_sound (lm rm : Int) (le re : Nat) :
    valLte (.num lm le) (.num rm re) = true ↔
      lm * (10 ^ re : Nat) ≤ rm * (10 ^ le : Nat) := by
  simp only [valLte, numLt, numScaled, Bool.not_eq_true']
  exact ⟨fun h => Int.not_lt.mp (of_decide_eq_false h), fun h => decide_eq_false (Int.not_lt.mpr h)⟩

theorem predicate_in_sound (value : Val) (values : List Val) :
    valIn value (.arr values) = true ↔
      ∃ candidate, candidate ∈ values ∧ valEq candidate value = true := by
  unfold valIn containsVal
  exact List.any_eq_true

theorem predicate_not_in_non_array_false (value right : Val)
    (h : ∀ values, right ≠ .arr values) :
    valNotIn value right = false := by
  cases right <;> simp [valNotIn] at h ⊢

theorem exists_requirement_sound
    (env : Val)
    (trace : List ToolCall)
    (event : ToolCall)
    (requirement : RequirementIr)
    (hq : requirement.quantifier = .exists)
    (h : satisfiesRequirement env trace event requirement = true) :
    ∃ candidate, candidate ∈ trace ∧ candidateSatisfies env event requirement candidate = true := by
  unfold satisfiesRequirement at h
  rw [hq] at h
  exact List.any_eq_true.mp h

theorem none_requirement_sound
    (env : Val)
    (trace : List ToolCall)
    (event : ToolCall)
    (requirement : RequirementIr)
    (hq : requirement.quantifier = .none)
    (h : satisfiesRequirement env trace event requirement = true) :
    ∀ candidate, candidate ∈ trace -> candidateSatisfies env event requirement candidate = false := by
  unfold satisfiesRequirement at h
  rw [hq] at h
  have hanyFalse : trace.any (candidateSatisfies env event requirement) = false := by
    cases ha : trace.any (candidateSatisfies env event requirement) <;> simp [ha] at h ⊢
  intro candidate hc
  have hnotTrue := List.any_eq_false.mp hanyFalse candidate hc
  cases hv : candidateSatisfies env event requirement candidate <;> simp [hv] at hnotTrue ⊢

theorem forall_requirement_sound
    (env : Val)
    (trace : List ToolCall)
    (event : ToolCall)
    (requirement : RequirementIr)
    (hq : requirement.quantifier = .forall)
    (h : satisfiesRequirement env trace event requirement = true) :
    ∀ candidate, candidate ∈ trace ->
      inScope event requirement candidate = true ->
      predicatesHold env event candidate requirement.predicates = true := by
  unfold satisfiesRequirement at h
  rw [hq] at h
  intro candidate hc hs
  have hall := List.all_eq_true.mp h candidate hc
  simp [hs] at hall
  exact hall

theorem count_requirement_sound
    (env : Val)
    (trace : List ToolCall)
    (event : ToolCall)
    (requirement : RequirementIr)
    (compare : CountCompareIr)
    (rhs : Nat)
    (hq : requirement.quantifier = .count)
    (hc : requirement.compare = some compare)
    (hr : countRhs? env event compare = some rhs)
    (h : satisfiesRequirement env trace event requirement = true) :
    compareCount (countBool trace (candidateSatisfies env event requirement)) compare.op rhs =
      true := by
  unfold satisfiesRequirement at h
  rw [hq, hc] at h
  simp [hr] at h
  exact h

theorem count_requirement_fails_without_valid_rhs
    (env : Val)
    (trace : List ToolCall)
    (event : ToolCall)
    (requirement : RequirementIr)
    (compare : CountCompareIr)
    (hq : requirement.quantifier = .count)
    (hc : requirement.compare = some compare)
    (hr : countRhs? env event compare = none) :
    satisfiesRequirement env trace event requirement = false := by
  unfold satisfiesRequirement
  rw [hq, hc]
  simp [hr]

theorem policy_pass_iff_all_requirements_pass
    (env : Val)
    (trace : List ToolCall)
    (event : ToolCall)
    (policy : PolicyIr) :
    satisfiesPolicy env trace event policy = true ↔
      ∀ requirement, requirement ∈ policy.requirements ->
        satisfiesRequirement env trace event requirement = true := by
  unfold satisfiesPolicy
  exact List.all_eq_true

end SenSysFormal
