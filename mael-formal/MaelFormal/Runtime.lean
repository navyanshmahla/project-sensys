import MaelFormal.Ir

namespace MaelFormal

def resolveRuntimePath (event candidate : ToolCall) (path : String) : Option Val :=
  if path = "event.step" then
    some (.num (Int.ofNat event.step))
  else if path = "candidate.metadata.agent_id" then
    some (.str candidate.agentId)
  else
    match path.splitOn "." with
    | ["event", "args", field] => lookup? field event.args
    | ["candidate", "args", field] => lookup? field candidate.args
    | ["candidate", "result", field] => lookup? field candidate.result
    | _ => none

def evalOperand (event candidate : ToolCall) : OperandIr -> Option Val
  | .const value => some value
  | .path path => resolveRuntimePath event candidate path

def valGt : Val -> Val -> Bool
  | .num left, .num right => left > right
  | _, _ => false

def valGte : Val -> Val -> Bool
  | .num left, .num right => left >= right
  | _, _ => false

def valLt : Val -> Val -> Bool
  | .num left, .num right => left < right
  | _, _ => false

def valLte : Val -> Val -> Bool
  | .num left, .num right => left <= right
  | _, _ => false

def valIn : Val -> Val -> Bool
  | value, .arr values => containsVal value values
  | _, _ => false

def evalPredicate (event candidate : ToolCall) (predicate : PredicateIr) : Bool :=
  match predicate.op with
  | .exists =>
      match predicate.left with
      | .path path => (resolveRuntimePath event candidate path).isSome
      | .const _ => false
  | .notExists =>
      match predicate.left with
      | .path path => (resolveRuntimePath event candidate path).isNone
      | .const _ => false
  | _ =>
      match evalOperand event candidate predicate.left, predicate.right.bind (evalOperand event candidate) with
      | some left, some right =>
          match predicate.op with
          | .eq => valEq left right
          | .neq => !valEq left right
          | .gt => valGt left right
          | .gte => valGte left right
          | .lt => valLt left right
          | .lte => valLte left right
          | .inList => valIn left right
          | .notInList => !valIn left right
          | .exists | .notExists => false
      | _, _ => false

def triggerMatches (policy : PolicyIr) (event : ToolCall) : Bool :=
  policy.trigger.tool = event.tool && policy.trigger.status = event.status

def patternMatches (requirement : RequirementIr) (candidate : ToolCall) : Bool :=
  requirement.patternTool = candidate.tool && requirement.patternStatus = candidate.status

def beforeScope (candidate event : ToolCall) : Bool :=
  candidate.step < event.step

def agentMatches (requirement : RequirementIr) (candidate : ToolCall) : Bool :=
  match requirement.agentIds with
  | none => true
  | some agents => contains candidate.agentId agents

def predicatesHold (event candidate : ToolCall) (predicates : List PredicateIr) : Bool :=
  predicates.all (fun predicate => evalPredicate event candidate predicate)

def candidateSatisfies (event : ToolCall) (requirement : RequirementIr) (candidate : ToolCall) :
    Bool :=
  patternMatches requirement candidate
    && beforeScope candidate event
    && agentMatches requirement candidate
    && predicatesHold event candidate requirement.predicates

def compareCount (n : Nat) (compare : CountCompare) : Bool :=
  match compare.op with
  | .eq => n = compare.rhs.toNat
  | .neq => n != compare.rhs.toNat
  | .gt => n > compare.rhs.toNat
  | .gte => n >= compare.rhs.toNat
  | .lt => n < compare.rhs.toNat
  | .lte => n <= compare.rhs.toNat
  | _ => false

def satisfiesRequirement (trace : List ToolCall) (event : ToolCall) (requirement : RequirementIr) :
    Bool :=
  match requirement.quantifier with
  | .exists => trace.any (candidateSatisfies event requirement)
  | .none => !(trace.any (candidateSatisfies event requirement))
  | .forall =>
      trace.all (fun candidate =>
        if patternMatches requirement candidate && beforeScope candidate event && agentMatches requirement candidate
        then predicatesHold event candidate requirement.predicates
        else true)
  | .count =>
      match requirement.compare with
      | none => false
      | some compare => compareCount (countBool trace (candidateSatisfies event requirement)) compare

def satisfiesPolicy (trace : List ToolCall) (event : ToolCall) (policy : PolicyIr) : Bool :=
  policy.requirements.all (satisfiesRequirement trace event)

def triggeredPolicies (bundle : BundleIr) (event : ToolCall) : List PolicyIr :=
  bundle.policies.filter (fun policy => triggerMatches policy event)

def effectDecision : Effect -> Decision
  | .allow => .allow
  | .warn => .warn
  | .requireHumanApproval => .requireHumanApproval
  | .block => .block

def decisionSeverity : Decision -> Nat
  | .allow => 0
  | .warn => 1
  | .requireHumanApproval => 2
  | .block => 3

def maxDecision (left right : Decision) : Decision :=
  if decisionSeverity left < decisionSeverity right then right else left

def combineDecisions : List Decision -> Decision
  | [] => .allow
  | decision :: rest => maxDecision decision (combineDecisions rest)

def policyDecision (trace : List ToolCall) (event : ToolCall) (policy : PolicyIr) : Decision :=
  if satisfiesPolicy trace event policy then
    effectDecision policy.onPass
  else
    effectDecision policy.onFail

def triggeredPolicyDecisions
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall) :
    List Decision :=
  (triggeredPolicies bundle event).map (policyDecision trace event)

def enforce (bundle : BundleIr) (trace : List ToolCall) (event : ToolCall) : Decision :=
  combineDecisions (triggeredPolicyDecisions bundle trace event)

end MaelFormal
