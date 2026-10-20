import SenSysFormal.Ir

namespace SenSysFormal

/-- Array index segment: non-empty and all ASCII digits (no sign, no separators). -/
def parseIndex? (segment : String) : Option Nat :=
  if segment.isEmpty || !(segment.all Char.isDigit) then
    none
  else
    some (segment.foldl (fun acc c => acc * 10 + (c.toNat - '0'.toNat)) 0)

def resolveVal : Val -> List String -> Option Val
  | value, [] => some value
  | .obj fields, key :: rest =>
      match lookup? key fields with
      | some value => resolveVal value rest
      | none => none
  | .arr items, key :: rest =>
      match (parseIndex? key).bind (fun index => items[index]?) with
      | some value => resolveVal value rest
      | none => none
  | _, _ :: _ => none

def statusString : Status -> String
  | .proposed => "proposed"
  | .completed => "completed"
  | .failed => "failed"

def resolveToolCallPath (call : ToolCall) : List String -> Option Val
  | ["step"] => some (.num call.step 0)
  | ["tool"] => some (.str call.tool)
  | ["status"] => some (.str (statusString call.status))
  | ["tool_call_id"] => some (.str call.toolCallId)
  | "args" :: rest => resolveVal call.args rest
  | "result" :: rest => call.result.bind (fun result => resolveVal result rest)
  | "error" :: rest => call.error.bind (fun error => resolveVal error rest)
  | "metadata" :: field :: rest =>
      (lookup? field call.metadata).bind (fun value => resolveVal value rest)
  | _ => none

def resolveRuntimePath (env : Val) (event : ToolCall) (candidate : Option ToolCall)
    (path : String) : Option Val :=
  match path.splitOn "." with
  | "event" :: rest => resolveToolCallPath event rest
  | "candidate" :: rest => candidate.bind (fun candidate => resolveToolCallPath candidate rest)
  | "env" :: rest => resolveVal env rest
  | _ => none

def evalOperand (env : Val) (event : ToolCall) (candidate : Option ToolCall) :
    OperandIr -> Option Val
  | .const value => some value
  | .path path => resolveRuntimePath env event candidate path

def valGt : Val -> Val -> Bool
  | .num lm le, .num rm re => numLt rm re lm le
  | _, _ => false

def valGte : Val -> Val -> Bool
  | .num lm le, .num rm re => !numLt lm le rm re
  | _, _ => false

def valLt : Val -> Val -> Bool
  | .num lm le, .num rm re => numLt lm le rm re
  | _, _ => false

def valLte : Val -> Val -> Bool
  | .num lm le, .num rm re => !numLt rm re lm le
  | _, _ => false

def valIn : Val -> Val -> Bool
  | value, .arr values => containsVal value values
  | _, _ => false

/-- `not_in` is false when the right side is not an array (literal, fail-closed). -/
def valNotIn : Val -> Val -> Bool
  | value, .arr values => !containsVal value values
  | _, _ => false

def evalPredicate (env : Val) (event : ToolCall) (candidate : Option ToolCall)
    (predicate : PredicateIr) : Bool :=
  match predicate.op with
  | .exists =>
      match predicate.left with
      | .path path => (resolveRuntimePath env event candidate path).isSome
      | .const _ => false
  | .notExists =>
      match predicate.left with
      | .path path => (resolveRuntimePath env event candidate path).isNone
      | .const _ => false
  | _ =>
      match evalOperand env event candidate predicate.left,
        predicate.right.bind (evalOperand env event candidate) with
      | some left, some right =>
          match predicate.op with
          | .eq => valEq left right
          | .neq => !valEq left right
          | .gt => valGt left right
          | .gte => valGte left right
          | .lt => valLt left right
          | .lte => valLte left right
          | .inList => valIn left right
          | .notInList => valNotIn left right
          | .exists | .notExists => false
      | _, _ => false

def triggerMatches (env : Val) (policy : PolicyIr) (event : ToolCall) : Bool :=
  policy.trigger.tool = event.tool
    && event.status = .proposed
    && policy.trigger.status = event.status
    && policy.trigger.predicates.all (evalPredicate env event none)

def patternMatches (requirement : RequirementIr) (candidate : ToolCall) : Bool :=
  requirement.patternTool = candidate.tool && requirement.patternStatus = candidate.status

def scopeMatches (scope : ScopeIr) (candidate event : ToolCall) : Bool :=
  match scope with
  | .before => candidate.step < event.step
  | .withinSteps window => candidate.step < event.step && event.step - candidate.step ≤ window
  | .withinTime window =>
      candidate.step < event.step
        && candidate.tsMicros ≤ event.tsMicros
        && event.tsMicros - candidate.tsMicros ≤ window

def agentMatches (requirement : RequirementIr) (candidate : ToolCall) : Bool :=
  match requirement.agentIds with
  | none => true
  | some agents => contains candidate.agentId agents

def inScope (event : ToolCall) (requirement : RequirementIr) (candidate : ToolCall) : Bool :=
  patternMatches requirement candidate
    && agentMatches requirement candidate
    && scopeMatches requirement.scope candidate event

def predicatesHold (env : Val) (event candidate : ToolCall) (predicates : List PredicateIr) :
    Bool :=
  predicates.all (fun predicate => evalPredicate env event (some candidate) predicate)

def candidateSatisfies (env : Val) (event : ToolCall) (requirement : RequirementIr)
    (candidate : ToolCall) : Bool :=
  inScope event requirement candidate && predicatesHold env event candidate requirement.predicates

def compareCount (n : Nat) (op : PredicateOp) (rhs : Nat) : Bool :=
  match op with
  | .eq => n = rhs
  | .neq => n != rhs
  | .gt => n > rhs
  | .gte => n >= rhs
  | .lt => n < rhs
  | .lte => n <= rhs
  | _ => false

/-- Count right-hand side must resolve to a non-negative integer (exponent 0). -/
def countRhs? (env : Val) (event : ToolCall) (compare : CountCompareIr) : Option Nat :=
  match evalOperand env event none compare.right with
  | some (.num mantissa 0) => if mantissa ≥ 0 then some mantissa.toNat else none
  | _ => none

def satisfiesRequirement (env : Val) (trace : List ToolCall) (event : ToolCall)
    (requirement : RequirementIr) : Bool :=
  match requirement.quantifier with
  | .exists => trace.any (candidateSatisfies env event requirement)
  | .none => !(trace.any (candidateSatisfies env event requirement))
  | .forall =>
      trace.all (fun candidate =>
        if inScope event requirement candidate
        then predicatesHold env event candidate requirement.predicates
        else true)
  | .count =>
      match requirement.compare with
      | none => false
      | some compare =>
          match countRhs? env event compare with
          | none => false
          | some rhs =>
              compareCount (countBool trace (candidateSatisfies env event requirement))
                compare.op rhs

def satisfiesPolicy (env : Val) (trace : List ToolCall) (event : ToolCall) (policy : PolicyIr) :
    Bool :=
  policy.requirements.all (satisfiesRequirement env trace event)

def triggeredPolicies (bundle : BundleIr) (event : ToolCall) : List PolicyIr :=
  bundle.policies.filter (fun policy => triggerMatches bundle.env policy event)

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

def policyDecision (env : Val) (trace : List ToolCall) (event : ToolCall) (policy : PolicyIr) :
    Decision :=
  if satisfiesPolicy env trace event policy then
    effectDecision policy.onPass
  else
    effectDecision policy.onFail

def triggeredPolicyDecisions
    (bundle : BundleIr)
    (trace : List ToolCall)
    (event : ToolCall) :
    List Decision :=
  (triggeredPolicies bundle event).map (policyDecision bundle.env trace event)

/-- Non-proposed events get `malformedEvent`; proposed events no policy triggers on
get `unmatchedTool` (fail-closed by default); otherwise the most severe triggered
policy decision wins. -/
def enforce (bundle : BundleIr) (trace : List ToolCall) (event : ToolCall) : Decision :=
  if event.status ≠ .proposed then
    bundle.malformedEvent
  else
    match triggeredPolicies bundle event with
    | [] => bundle.unmatchedTool
    | _ :: _ => combineDecisions (triggeredPolicyDecisions bundle trace event)

/-! Decision certificates, built from the same functions `enforce` uses. -/

structure RequirementCertificate where
  requirementId : String
  quantifier : Quantifier
  passed : Bool
  candidateEventIds : List String
  witnessEventIds : List String
  failedPredicateIndexes : List Nat
deriving Repr

structure PolicyCertificate where
  policyId : String
  passed : Bool
  decision : Decision
  requirements : List RequirementCertificate
deriving Repr

structure DecisionCertificate where
  decision : Decision
  policies : List PolicyCertificate
deriving Repr

def failedIndexes (holds : PredicateIr -> Bool) : Nat -> List PredicateIr -> List Nat
  | _, [] => []
  | index, predicate :: rest =>
      if holds predicate then failedIndexes holds (index + 1) rest
      else index :: failedIndexes holds (index + 1) rest

def mergeIndexes (acc new : List Nat) : List Nat :=
  acc ++ new.filter (fun index => !acc.contains index)

def certifyRequirement (env : Val) (trace : List ToolCall) (event : ToolCall)
    (requirement : RequirementIr) : RequirementCertificate :=
  let candidates := trace.filter (inScope event requirement)
  let witnesses := candidates.filter
    (fun candidate => predicatesHold env event candidate requirement.predicates)
  let failed := candidates.foldl
    (fun acc candidate =>
      mergeIndexes acc
        (failedIndexes (evalPredicate env event (some candidate)) 0 requirement.predicates))
    []
  { requirementId := requirement.id
    quantifier := requirement.quantifier
    passed := satisfiesRequirement env trace event requirement
    candidateEventIds := candidates.map (·.toolCallId)
    witnessEventIds := witnesses.map (·.toolCallId)
    failedPredicateIndexes := failed }

def certifyPolicy (env : Val) (trace : List ToolCall) (event : ToolCall) (policy : PolicyIr) :
    PolicyCertificate :=
  { policyId := policy.id
    passed := satisfiesPolicy env trace event policy
    decision := policyDecision env trace event policy
    requirements := policy.requirements.map (certifyRequirement env trace event) }

def certify (bundle : BundleIr) (trace : List ToolCall) (event : ToolCall) :
    DecisionCertificate :=
  { decision := enforce bundle trace event
    policies :=
      if event.status ≠ .proposed then []
      else (triggeredPolicies bundle event).map (certifyPolicy bundle.env trace event) }

end SenSysFormal
