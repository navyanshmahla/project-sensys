import MaelFormal.Runtime

namespace MaelFormal

theorem triggered_policy_iff_trigger_matches_event (bundle : BundleIr) (event : ToolCall) (policy : PolicyIr) :
    policy ∈ triggeredPolicies bundle event ↔ policy ∈ bundle.policies ∧ triggerMatches policy event := by
  unfold triggeredPolicies
  simp

theorem candidate_matches_pattern_iff_tool_status_match
    (requirement : RequirementIr)
    (candidate : ToolCall) :
    patternMatches requirement candidate = true ↔
      requirement.patternTool = candidate.tool ∧ requirement.patternStatus = candidate.status := by
  unfold patternMatches
  simp

theorem scope_before_sound (candidate event : ToolCall) :
    beforeScope candidate event = true ↔ candidate.step < event.step := by
  unfold beforeScope
  simp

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

theorem predicate_eq_sound (event candidate : ToolCall) (left right : OperandIr) :
    evalPredicate event candidate { left := left, op := .eq, right := some right } = true ↔
      ∃ leftVal rightVal,
        evalOperand event candidate left = some leftVal ∧
        evalOperand event candidate right = some rightVal ∧
        valEq leftVal rightVal = true := by
  unfold evalPredicate
  cases hl : evalOperand event candidate left with
  | none =>
      simp
  | some leftVal =>
      cases hr : evalOperand event candidate right with
      | none =>
          simp [hr]
      | some rightVal =>
          simp [hr]

theorem predicate_exists_sound (event candidate : ToolCall) (path : String) :
    evalPredicate event candidate { left := .path path, op := .exists, right := none } = true ↔
      (resolveRuntimePath event candidate path).isSome := by
  unfold evalPredicate
  cases h : resolveRuntimePath event candidate path <;> simp [h]

theorem predicate_not_exists_sound (event candidate : ToolCall) (path : String) :
    evalPredicate event candidate { left := .path path, op := .notExists, right := none } = true ↔
      (resolveRuntimePath event candidate path).isNone := by
  unfold evalPredicate
  cases h : resolveRuntimePath event candidate path <;> simp [h]

theorem predicate_gt_sound (left right : Int) :
    valGt (.num left) (.num right) = true ↔ left > right := by
  unfold valGt
  simp

theorem predicate_gte_sound (left right : Int) :
    valGte (.num left) (.num right) = true ↔ left >= right := by
  unfold valGte
  simp

theorem predicate_lt_sound (left right : Int) :
    valLt (.num left) (.num right) = true ↔ left < right := by
  unfold valLt
  simp

theorem predicate_lte_sound (left right : Int) :
    valLte (.num left) (.num right) = true ↔ left <= right := by
  unfold valLte
  simp

theorem predicate_in_sound (value : Val) (values : List Val) :
    valIn value (.arr values) = true ↔
      ∃ candidate, candidate ∈ values ∧ valEq candidate value = true := by
  unfold valIn containsVal
  exact List.any_eq_true

theorem exists_requirement_sound
    (trace : List ToolCall)
    (event : ToolCall)
    (requirement : RequirementIr)
    (hq : requirement.quantifier = .exists)
    (h : satisfiesRequirement trace event requirement = true) :
    ∃ candidate, candidate ∈ trace ∧ candidateSatisfies event requirement candidate = true := by
  unfold satisfiesRequirement at h
  rw [hq] at h
  exact List.any_eq_true.mp h

theorem none_requirement_sound
    (trace : List ToolCall)
    (event : ToolCall)
    (requirement : RequirementIr)
    (hq : requirement.quantifier = .none)
    (h : satisfiesRequirement trace event requirement = true) :
    ∀ candidate, candidate ∈ trace -> candidateSatisfies event requirement candidate = false := by
  unfold satisfiesRequirement at h
  rw [hq] at h
  have hanyFalse : trace.any (candidateSatisfies event requirement) = false := by
    cases ha : trace.any (candidateSatisfies event requirement) <;> simp [ha] at h ⊢
  intro candidate hc
  have hnotTrue := List.any_eq_false.mp hanyFalse candidate hc
  cases hv : candidateSatisfies event requirement candidate <;> simp [hv] at hnotTrue ⊢

theorem forall_requirement_sound
    (trace : List ToolCall)
    (event : ToolCall)
    (requirement : RequirementIr)
    (hq : requirement.quantifier = .forall)
    (h : satisfiesRequirement trace event requirement = true) :
    ∀ candidate, candidate ∈ trace ->
      patternMatches requirement candidate = true ->
      beforeScope candidate event = true ->
      agentMatches requirement candidate = true ->
      predicatesHold event candidate requirement.predicates = true := by
  unfold satisfiesRequirement at h
  rw [hq] at h
  intro candidate hc hp hb ha
  have hall := List.all_eq_true.mp h candidate hc
  simp [hp, hb, ha] at hall
  exact hall

theorem count_requirement_sound
    (trace : List ToolCall)
    (event : ToolCall)
    (requirement : RequirementIr)
    (compare : CountCompare)
    (hq : requirement.quantifier = .count)
    (hc : requirement.compare = some compare)
    (h : satisfiesRequirement trace event requirement = true) :
    compareCount (countBool trace (candidateSatisfies event requirement)) compare = true := by
  unfold satisfiesRequirement at h
  rw [hq, hc] at h
  exact h

theorem policy_pass_iff_all_requirements_pass
    (trace : List ToolCall)
    (event : ToolCall)
    (policy : PolicyIr) :
    satisfiesPolicy trace event policy = true ↔
      ∀ requirement, requirement ∈ policy.requirements ->
        satisfiesRequirement trace event requirement = true := by
  unfold satisfiesPolicy
  exact List.all_eq_true

end MaelFormal
