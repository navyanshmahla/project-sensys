import Lean
import SenSysFormal.Stateful

/-!
FFI surface for the native kernel.

The host (Rust) owns validation, ordering checks, hashing and snapshots. It hands
Lean a decoded `KernelState` once, appends events to it, and asks for decisions.
Inputs are JSON produced by serde_json from the canonical IR, with two host-side
additions: `ts_micros` on each tool call (parsed UTC timestamp) and `window_micros`
on `within_time` scopes (parsed window).
-/

namespace SenSysFormal

open Lean

def ffiErrorString : String := "__sensys_error__"

def requireField (json : Json) (field : String) : Except String Json :=
  json.getObjVal? field

def requireString (json : Json) (field : String) : Except String String := do
  (← requireField json field).getStr?

def optionalField (json : Json) (field : String) : Option Json :=
  match json.getObjVal? field with
  | .ok .null => none
  | .ok value => some value
  | .error _ => none

def decodeStatus : String -> Except String Status
  | "proposed" => .ok .proposed
  | "completed" => .ok .completed
  | "failed" => .ok .failed
  | value => .error s!"unknown status {value}"

def decodeQuantifier : String -> Except String Quantifier
  | "exists" => .ok .exists
  | "none" => .ok .none
  | "forall" => .ok .forall
  | "count" => .ok .count
  | value => .error s!"unknown quantifier {value}"

def decodePredicateOp : String -> Except String PredicateOp
  | "eq" => .ok .eq
  | "neq" => .ok .neq
  | "gt" => .ok .gt
  | "gte" => .ok .gte
  | "lt" => .ok .lt
  | "lte" => .ok .lte
  | "in" => .ok .inList
  | "not_in" => .ok .notInList
  | "exists" => .ok .exists
  | "not_exists" => .ok .notExists
  | value => .error s!"unknown predicate op {value}"

def decodeCountOp : String -> Except String PredicateOp
  | "eq" => .ok .eq
  | "neq" => .ok .neq
  | "gt" => .ok .gt
  | "gte" => .ok .gte
  | "lt" => .ok .lt
  | "lte" => .ok .lte
  | value => .error s!"unknown count compare op {value}"

def decodeEffect : String -> Except String Effect
  | "allow" => .ok .allow
  | "block" => .ok .block
  | "warn" => .ok .warn
  | "require_human_approval" => .ok .requireHumanApproval
  | value => .error s!"unknown effect {value}"

def decodeRuntimeDecision : String -> Except String Decision
  | "allow" => .ok .allow
  | "block" => .ok .block
  | "warn" => .ok .warn
  | value => .error s!"unknown runtime decision {value}"

instance : Inhabited Val := ⟨.null⟩

partial def decodeVal : Json -> Val
  | .str value => .str value
  | .num value => .num value.mantissa value.exponent
  | .bool value => .bool value
  | .null => .null
  | .arr values => .arr (values.toList.map decodeVal)
  | .obj fields => .obj (fields.toList.map fun (key, value) => (key, decodeVal value))

def decodeObjectFields (json : Json) : Except String (List (String × Val)) := do
  let object ← json.getObj?
  pure (object.toList.map fun (key, value) => (key, decodeVal value))

def decodeOperand (json : Json) : Except String OperandIr := do
  match json.getObjVal? "path" with
  | .ok pathJson => .ok (.path (← pathJson.getStr?))
  | .error _ =>
      match json.getObjVal? "const" with
      | .ok constJson => .ok (.const (decodeVal constJson))
      | .error _ => .error "operand must contain path or const"

def decodePredicate (json : Json) : Except String PredicateIr := do
  let left ← decodeOperand (← requireField json "left")
  let op ← decodePredicateOp (← requireString json "op")
  let right ← match optionalField json "right" with
    | some rightJson => do pure (some (← decodeOperand rightJson))
    | none => pure none
  pure { left, op, right }

def decodePredicates (json : Json) : Except String (List PredicateIr) := do
  match optionalField json "where" with
  | none => pure []
  | some predicatesJson => (← predicatesJson.getArr?).toList.mapM decodePredicate

def decodeTrigger (json : Json) : Except String TriggerIr := do
  let tool ← requireString json "tool"
  let status ← decodeStatus (← requireString json "status")
  let predicates ← decodePredicates json
  pure { tool, status, predicates }

def decodeScope (json : Json) : Except String ScopeIr := do
  let relation ← requireString json "relation"
  let anchor ← requireString json "anchor"
  match relation, anchor with
  | "before", "event.step" => pure .before
  | "within_steps", "event.step" =>
      pure (.withinSteps (← (← requireField json "window").getNat?))
  | "within_time", "event.metadata.timestamp" =>
      let micros ← (← requireField json "window_micros").getInt?
      if micros > 0 then pure (.withinTime micros)
      else .error "within_time window must be positive"
  | relation, anchor => .error s!"unsupported scope {relation} {anchor}"

def decodeAgents (json : Json) : Except String (Option (List String)) := do
  match optionalField json "agent_ids" with
  | none => pure none
  | some agentsJson =>
      let agents ← agentsJson.getArr?
      let decoded ← agents.toList.mapM Json.getStr?
      pure (some decoded)

def decodeCountCompare (json : Json) : Except String CountCompareIr := do
  let op ← decodeCountOp (← requireString json "op")
  let right ← decodeOperand (← requireField json "right")
  pure { op, right }

def decodeRequirement (json : Json) : Except String RequirementIr := do
  let id ← requireString json "requirement_id"
  let quantifier ← decodeQuantifier (← requireString json "quantifier")
  let scope ← decodeScope (← requireField json "scope")
  let pattern ← requireField json "pattern"
  let patternTool ← requireString pattern "tool"
  let patternStatus ← decodeStatus (← requireString pattern "status")
  let agentIds ← decodeAgents json
  let predicates ← decodePredicates json
  let compare ← match optionalField json "compare" with
    | some compareJson => do pure (some (← decodeCountCompare compareJson))
    | none => pure none
  pure { id, quantifier, scope, patternTool, patternStatus, agentIds, predicates, compare }

def decodePolicy (json : Json) : Except String PolicyIr := do
  let id ← requireString json "policy_id"
  let description ← requireString json "description"
  let trigger ← decodeTrigger (← requireField json "trigger")
  let requirementsJson ← (← requireField json "requirements").getArr?
  let requirements ← requirementsJson.toList.mapM decodeRequirement
  let effectJson ← requireField json "effect"
  let onPass ← decodeEffect (← requireString effectJson "on_pass")
  let onFail ← decodeEffect (← requireString effectJson "on_fail")
  pure { id, description, trigger, requirements, onPass, onFail }

/-- Input: `{"bundle": CompiledSenSysBundleIr, "env": <json>}`. -/
def decodeKernelInput (json : Json) : Except String BundleIr := do
  let bundle ← requireField json "bundle"
  let policyBundle ← requireField bundle "policy_bundle"
  let policiesJson ← (← requireField policyBundle "policies").getArr?
  let policies ← policiesJson.toList.mapM decodePolicy
  let defaults ← requireField bundle "runtime_defaults"
  let unmatchedTool ← decodeRuntimeDecision (← requireString defaults "unmatched_tool")
  let malformedEvent ← decodeRuntimeDecision (← requireString defaults "malformed_event")
  let env := match json.getObjVal? "env" with
    | .ok envJson => decodeVal envJson
    | .error _ => .null
  pure { policies, unmatchedTool, malformedEvent, env }

def decodeToolCall (json : Json) : Except String ToolCall := do
  let toolCallId ← requireString json "tool_call_id"
  let step ← (← requireField json "step").getNat?
  let tool ← requireString json "tool"
  let status ← decodeStatus (← requireString json "status")
  let args := decodeVal (← requireField json "args")
  let result := (optionalField json "result").map decodeVal
  let error := (optionalField json "error").map decodeVal
  let metadataJson ← requireField json "metadata"
  let metadata ← decodeObjectFields metadataJson
  let agentId ← requireString metadataJson "agent_id"
  let tsMicros ← (← requireField json "ts_micros").getInt?
  pure { toolCallId, step, tool, status, args, result, error, agentId, tsMicros, metadata }

def decisionString : Decision -> String
  | .allow => "allow"
  | .warn => "warn"
  | .requireHumanApproval => "require_human_approval"
  | .block => "block"

def quantifierString : Quantifier -> String
  | .exists => "exists"
  | .none => "none"
  | .forall => "forall"
  | .count => "count"

def encodeRequirementCertificate (cert : RequirementCertificate) : Json :=
  .mkObj [
    ("requirement_id", .str cert.requirementId),
    ("quantifier", .str (quantifierString cert.quantifier)),
    ("passed", .bool cert.passed),
    ("candidate_event_ids", .arr (cert.candidateEventIds.map Json.str).toArray),
    ("witness_event_ids", .arr (cert.witnessEventIds.map Json.str).toArray),
    ("failed_predicate_indexes",
      .arr (cert.failedPredicateIndexes.map fun (index : Nat) => Json.num (Int.ofNat index)).toArray)
  ]

def encodePolicyCertificate (cert : PolicyCertificate) : Json :=
  .mkObj [
    ("policy_id", .str cert.policyId),
    ("passed", .bool cert.passed),
    ("decision", .str (decisionString cert.decision)),
    ("requirements", .arr (cert.requirements.map encodeRequirementCertificate).toArray)
  ]

def encodeDecisionCertificate (cert : DecisionCertificate) : Json :=
  .mkObj [
    ("decision", .str (decisionString cert.decision)),
    ("policies", .arr (cert.policies.map encodePolicyCertificate).toArray)
  ]

@[export sensys_lean_new_state]
def leanNewState (inputJson : String) : Option KernelState :=
  match Json.parse inputJson >>= decodeKernelInput with
  | .ok bundle => some (newState bundle)
  | .error _ => none

@[export sensys_lean_append_event]
def leanAppendEvent (state : KernelState) (eventJson : String) : Option KernelState :=
  match Json.parse eventJson >>= decodeToolCall with
  | .ok event => some (appendEvent state event)
  | .error _ => none

@[export sensys_lean_decide]
def leanDecide (state : KernelState) (eventJson : String) : String :=
  match Json.parse eventJson >>= decodeToolCall with
  | .ok event => (encodeDecisionCertificate (certify state.bundle state.trace event)).compress
  | .error _ => ffiErrorString

end SenSysFormal
