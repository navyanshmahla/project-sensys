import SenSysFormal.Basic

namespace SenSysFormal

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
  predicates : List PredicateIr := []
deriving Repr

/-- Candidate scope relative to the proposed event. Windows are validated
(positive, parsed) by the host before they reach the kernel. -/
inductive ScopeIr where
  | before
  | withinSteps : Nat -> ScopeIr
  | withinTime : Int -> ScopeIr
deriving DecidableEq, Repr

structure CountCompareIr where
  op : PredicateOp
  right : OperandIr
deriving Repr

structure RequirementIr where
  id : String
  quantifier : Quantifier
  scope : ScopeIr := .before
  patternTool : String
  patternStatus : Status
  agentIds : Option (List String)
  predicates : List PredicateIr
  compare : Option CountCompareIr
deriving Repr

structure PolicyIr where
  id : String
  description : String
  trigger : TriggerIr
  requirements : List RequirementIr
  onPass : Effect
  onFail : Effect
deriving Repr

/-- A tool call as seen by the kernel. `tsMicros` is the UTC timestamp parsed
once by the host ledger; `metadata` holds every metadata field (including
`agent_id`, `run_id`, `timestamp`) for path resolution. -/
structure ToolCall where
  toolCallId : String := ""
  step : Nat
  tool : String
  status : Status
  args : Val := .obj []
  result : Option Val := none
  error : Option Val := none
  agentId : String
  tsMicros : Int := 0
  metadata : List (String × Val) := []
deriving Repr

structure BundleIr where
  policies : List PolicyIr
  unmatchedTool : Decision := .block
  malformedEvent : Decision := .block
  /-- Runtime context (`env.*` paths). Carried with the bundle inside the kernel. -/
  env : Val := .null
deriving Repr

end SenSysFormal
