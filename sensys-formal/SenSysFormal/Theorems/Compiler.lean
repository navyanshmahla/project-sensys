import SenSysFormal.Theorems.Lower
import SenSysFormal.Theorems.Validate

namespace SenSysFormal

theorem validated_lowering_preserves_trigger_tool
    (symbols : Symbols)
    (policy : PolicyAst)
    (_h : validatePolicy symbols policy = Except.ok ()) :
    (lowerPolicy policy).trigger.tool = policy.trigger.tool := by
  exact lower_preserves_trigger_tool policy

theorem validated_lowering_preserves_requirement_quantifier
    (symbols : Symbols)
    (policy : PolicyAst)
    (requirement : RequirementAst)
    (_h : validatePolicy symbols policy = Except.ok ()) :
    (lowerRequirement requirement).quantifier = requirement.quantifier := by
  exact lower_preserves_requirement_quantifier requirement

theorem validated_lowering_preserves_predicate_operator
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (predicate : PredicateAst)
    (h : validatePredicate symbols eventTool candidateTool predicate = Except.ok ()) :
    predicateTypechecks symbols eventTool candidateTool predicate = true
      ∧ (lowerPredicate predicate).op = predicate.op := by
  constructor
  · exact validate_predicate_success_typechecks symbols eventTool candidateTool predicate h
  · exact lower_preserves_predicate_ops predicate

theorem validated_lowering_preserves_policy_effects
    (symbols : Symbols)
    (policy : PolicyAst)
    (_h : validatePolicy symbols policy = Except.ok ()) :
    (lowerPolicy policy).onPass = policy.onPass ∧ (lowerPolicy policy).onFail = policy.onFail := by
  exact lower_preserves_effects policy

theorem validated_lowering_produces_trigger_with_known_tool
    (symbols : Symbols)
    (policy : PolicyAst)
    (h : validatePolicy symbols policy = Except.ok ()) :
    toolExists symbols (lowerPolicy policy).trigger.tool := by
  rw [lower_preserves_trigger_tool policy]
  exact validate_success_tools_exist symbols policy h

end SenSysFormal
