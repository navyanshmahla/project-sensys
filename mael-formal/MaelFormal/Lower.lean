import MaelFormal.Ast
import MaelFormal.Ir

namespace MaelFormal

def lowerOperand : OperandAst -> OperandIr
  | .path path => .path path
  | .const value => .const value

def lowerPredicate (predicate : PredicateAst) : PredicateIr :=
  { left := lowerOperand predicate.left
    op := predicate.op
    right := predicate.right.map lowerOperand }

def lowerTrigger (trigger : TriggerAst) : TriggerIr :=
  { tool := trigger.tool, status := trigger.status }

def lowerRequirement (requirement : RequirementAst) : RequirementIr :=
  { id := requirement.id
    quantifier := requirement.quantifier
    patternTool := requirement.patternTool
    patternStatus := requirement.patternStatus
    agentIds := requirement.agentIds
    predicates := requirement.predicates.map lowerPredicate
    compare := requirement.compare }

def lowerPolicy (policy : PolicyAst) : PolicyIr :=
  { id := policy.id
    description := policy.description
    trigger := lowerTrigger policy.trigger
    requirements := policy.requirements.map lowerRequirement
    onPass := policy.onPass
    onFail := policy.onFail }

def lowerBundle (bundle : BundleAst) : BundleIr :=
  { policies := bundle.policies.map lowerPolicy }

end MaelFormal
