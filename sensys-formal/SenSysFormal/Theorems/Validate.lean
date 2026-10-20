import SenSysFormal.Validate

namespace SenSysFormal

theorem validate_rejects_unknown_trigger_tool
    (symbols : Symbols)
    (policy : PolicyAst)
    (h : tool? symbols policy.trigger.tool = none) :
    validatePolicy symbols policy = Except.error (.unknownTool policy.trigger.tool) := by
  unfold validatePolicy
  rw [h]
  rfl

theorem validate_success_trigger_tool_exists
    (symbols : Symbols)
    (policy : PolicyAst)
    (h : validatePolicy symbols policy = Except.ok ()) :
    (tool? symbols policy.trigger.tool).isSome := by
  unfold validatePolicy at h
  cases ht : tool? symbols policy.trigger.tool with
  | none =>
      rw [ht] at h
      contradiction
  | some tool =>
      simp

theorem validate_success_tools_exist
    (symbols : Symbols)
    (policy : PolicyAst)
    (h : validatePolicy symbols policy = Except.ok ()) :
    toolExists symbols policy.trigger.tool := by
  have hs := validate_success_trigger_tool_exists symbols policy h
  unfold toolExists
  exact hs

theorem validate_rejects_unknown_path_in_predicate
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (path : String)
    (op : PredicateOp)
    (right : Option OperandAst)
    (h : resolvePath symbols eventTool candidateTool path = none) :
    validatePredicate symbols eventTool candidateTool { left := .path path, op := op, right := right }
      ≠ Except.ok () := by
  intro hok
  unfold validatePredicate predicateTypechecks inferOperandType at hok
  simp [h] at hok

theorem validate_rejects_bad_operator_types
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (leftPath rightPath : String)
    (op : PredicateOp)
    (leftTy rightTy : Ty)
    (hl : resolvePath symbols eventTool candidateTool leftPath = some leftTy)
    (hr : resolvePath symbols eventTool candidateTool rightPath = some rightTy)
    (hbad : predicateTypesValid op leftTy rightTy = false)
    (_hnotExists : op ≠ .exists)
    (_hnotNotExists : op ≠ .notExists) :
    predicateTypechecks symbols eventTool candidateTool
      { left := .path leftPath, op := op, right := some (.path rightPath) }
      = false := by
  unfold predicateTypechecks inferOperandType
  simp [hl, hr, hbad]

theorem validate_predicate_success_paths_resolve
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (predicate : PredicateAst)
    (h : validatePredicate symbols eventTool candidateTool predicate = Except.ok ()) :
    predicatePathsResolve symbols eventTool candidateTool predicate = true := by
  unfold validatePredicate at h
  by_cases ht : predicateTypechecks symbols eventTool candidateTool predicate = true
  · clear h
    unfold predicatePathsResolve operandResolves at ⊢
    unfold predicateTypechecks at ht
    cases hl : inferOperandType symbols eventTool candidateTool predicate.left with
    | none =>
        simp [hl] at ht
    | some leftTy =>
        cases hop : predicate.op <;> cases hrOpt : predicate.right <;> simp [hl, hop, hrOpt] at ht ⊢
        all_goals
          try rfl
          rename_i right
          cases hr : inferOperandType symbols eventTool candidateTool right with
          | none =>
              simp [hr] at ht
          | some rightTy =>
              simp
  · simp [ht] at h

theorem validate_predicate_success_typechecks
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (predicate : PredicateAst)
    (h : validatePredicate symbols eventTool candidateTool predicate = Except.ok ()) :
    predicateTypechecks symbols eventTool candidateTool predicate = true := by
  unfold validatePredicate at h
  by_cases ht : predicateTypechecks symbols eventTool candidateTool predicate = true
  · exact ht
  · simp [ht] at h

theorem validate_rejects_unknown_agent
    (symbols : Symbols)
    (_eventTool : ToolSchemaAst)
    (_requirement : RequirementAst)
    (agent : String)
    (agents : List String)
    (hmissing : agentExists symbols agent = false)
    (_hin : agent ∈ agent :: agents) :
    (agent :: agents).all (agentExists symbols) = false := by
  simp [hmissing]

theorem validate_rejects_unknown_requirement_tool
    (symbols : Symbols)
    (_eventTool : ToolSchemaAst)
    (requirement : RequirementAst)
    (h : tool? symbols requirement.patternTool = none) :
    toolExists symbols requirement.patternTool = false := by
  unfold toolExists
  rw [h]
  rfl

end SenSysFormal
