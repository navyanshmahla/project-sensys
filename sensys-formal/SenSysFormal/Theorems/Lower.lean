import SenSysFormal.Lower

namespace SenSysFormal

theorem lower_preserves_requirement_quantifier (requirement : RequirementAst) :
    (lowerRequirement requirement).quantifier = requirement.quantifier := by
  rfl

theorem lower_preserves_requirement_pattern_tool (requirement : RequirementAst) :
    (lowerRequirement requirement).patternTool = requirement.patternTool := by
  rfl

theorem lower_preserves_requirement_pattern_status (requirement : RequirementAst) :
    (lowerRequirement requirement).patternStatus = requirement.patternStatus := by
  rfl

theorem lower_preserves_agent_filters (requirement : RequirementAst) :
    (lowerRequirement requirement).agentIds = requirement.agentIds := by
  rfl

theorem lower_preserves_count_compare (requirement : RequirementAst) :
    (lowerRequirement requirement).compare = requirement.compare.map lowerCountCompare := by
  rfl

theorem lower_preserves_trigger_tool (policy : PolicyAst) :
    (lowerPolicy policy).trigger.tool = policy.trigger.tool := by
  rfl

theorem lower_preserves_trigger_status (policy : PolicyAst) :
    (lowerPolicy policy).trigger.status = policy.trigger.status := by
  rfl

theorem lower_preserves_policy_id (policy : PolicyAst) :
    (lowerPolicy policy).id = policy.id := by
  rfl

theorem lower_preserves_effects (policy : PolicyAst) :
    (lowerPolicy policy).onPass = policy.onPass ∧ (lowerPolicy policy).onFail = policy.onFail := by
  constructor <;> rfl

theorem lower_preserves_predicate_ops (predicate : PredicateAst) :
    (lowerPredicate predicate).op = predicate.op := by
  rfl

theorem lower_preserves_predicate_left_path (path : String) (op : PredicateOp) (right : Option OperandAst) :
    (lowerPredicate { left := .path path, op := op, right := right }).left = .path path := by
  rfl

theorem lower_preserves_description (policy : PolicyAst) :
    (lowerPolicy policy).description = policy.description := by
  rfl

theorem lower_preserves_requirement_id (requirement : RequirementAst) :
    (lowerRequirement requirement).id = requirement.id := by
  rfl

theorem lower_preserves_predicate_left_operand (predicate : PredicateAst) :
    (lowerPredicate predicate).left = lowerOperand predicate.left := by
  rfl

theorem lower_preserves_predicate_right_operand (predicate : PredicateAst) :
    (lowerPredicate predicate).right = predicate.right.map lowerOperand := by
  rfl

theorem lower_cannot_invert_quantifiers (requirement : RequirementAst) :
    (lowerRequirement requirement).quantifier = .exists -> requirement.quantifier = .exists := by
  intro h
  simpa [lowerRequirement] using h

theorem lowering_cannot_change_enforcement_effects (policy : PolicyAst) :
    (lowerPolicy policy).onPass = policy.onPass ∧ (lowerPolicy policy).onFail = policy.onFail := by
  exact lower_preserves_effects policy

theorem lowering_cannot_introduce_unknown_requirement_tool (requirement : RequirementAst) :
    (lowerRequirement requirement).patternTool = requirement.patternTool := by
  rfl

end SenSysFormal
