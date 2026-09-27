import MaelFormal.Basic

namespace MaelFormal

inductive OperandIr where
  | path : String -> OperandIr
  | const : Val -> OperandIr
deriving Repr

structure PredicateIr where
  left : OperandIr
  op : PredicateOp
  right : Option OperandIr
deriving Repr

structure TriggerIr where
  tool : String
  status : Status
deriving DecidableEq, Repr

structure RequirementIr where
  id : String
  quantifier : Quantifier
  patternTool : String
  patternStatus : Status
  agentIds : Option (List String)
  predicates : List PredicateIr
  compare : Option CountCompare
deriving Repr

structure PolicyIr where
  id : String
  description : String
  trigger : TriggerIr
  requirements : List RequirementIr
  onPass : Effect
  onFail : Effect
deriving Repr

structure ToolCall where
  step : Nat
  tool : String
  status : Status
  args : List (String × Val)
  result : List (String × Val)
  agentId : String
deriving Repr

structure BundleIr where
  policies : List PolicyIr
deriving Repr

end MaelFormal
