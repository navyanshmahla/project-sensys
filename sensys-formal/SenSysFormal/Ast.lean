import SenSysFormal.Basic

namespace SenSysFormal

inductive OperandAst where
  | path : String -> OperandAst
  | const : Val -> OperandAst
deriving Repr

structure PredicateAst where
  left : OperandAst
  op : PredicateOp
  right : Option OperandAst
deriving Repr

structure TriggerAst where
  tool : String
  status : Status
deriving DecidableEq, Repr

structure RequirementAst where
  id : String
  quantifier : Quantifier
  patternTool : String
  patternStatus : Status
  agentIds : Option (List String)
  predicates : List PredicateAst
  compare : Option CountCompare
deriving Repr

structure PolicyAst where
  id : String
  description : String
  trigger : TriggerAst
  requirements : List RequirementAst
  onPass : Effect
  onFail : Effect
deriving Repr

structure ToolSchemaAst where
  name : String
  args : List (String × Ty)
  result : List (String × Ty)
deriving DecidableEq, Repr

structure EnvAst where
  fields : List (String × Ty)
deriving DecidableEq, Repr

structure BundleAst where
  tools : List ToolSchemaAst
  env : EnvAst
  agents : List String
  policies : List PolicyAst
deriving Repr

end SenSysFormal
