import SenSysFormal.Parser

namespace SenSysFormal

theorem parse_tool_preserves_name (name : String) (args result : List (String × Ty)) :
    parseToolToken (.toolDecl name args result) = some { name := name, args := args, result := result } := by
  rfl

theorem parse_tool_success_eq (name : String) (args result : List (String × Ty)) (tool : ToolSchemaAst)
    (h : parseToolToken (.toolDecl name args result) = some tool) :
    tool = { name := name, args := args, result := result } := by
  simpa [parseToolToken] using h.symm

theorem parse_tool_preserves_args (name : String) (args result : List (String × Ty)) (tool : ToolSchemaAst)
    (h : parseToolToken (.toolDecl name args result) = some tool) :
    tool.args = args := by
  rw [parse_tool_success_eq name args result tool h]

theorem parse_tool_preserves_result (name : String) (args result : List (String × Ty)) (tool : ToolSchemaAst)
    (h : parseToolToken (.toolDecl name args result) = some tool) :
    tool.result = result := by
  rw [parse_tool_success_eq name args result tool h]

theorem parse_env_preserves_fields (fields : List (String × Ty)) :
    parseEnvToken (.envDecl fields) = some { fields := fields } := by
  rfl

theorem parse_agents_preserves_ids (agents : List String) :
    parseAgentsToken (.agentsDecl agents) = some agents := by
  rfl

theorem parse_policy_success_eq
    (id : String)
    (clauses : List PolicyClause)
    (policy : PolicyAst)
    (trigger : TriggerAst)
    (onPass onFail : Effect)
    (htrigger : clauseWhen? clauses = some trigger)
    (hpass : clauseOnPass? clauses = some onPass)
    (hfail : clauseOnFail? clauses = some onFail)
    (h : parsePolicyClauses id clauses = Except.ok policy) :
    policy = {
      id := id
      description := clauseDescription clauses
      trigger := trigger
      requirements := clauseRequirements clauses
      onPass := onPass
      onFail := onFail
    } := by
  unfold parsePolicyClauses at h
  simp [htrigger, hpass, hfail] at h
  injection h with hpolicy
  exact hpolicy.symm

theorem parse_policy_preserves_policy_id
    (id : String)
    (clauses : List PolicyClause)
    (policy : PolicyAst)
    (h : parsePolicyClauses id clauses = Except.ok policy) :
    policy.id = id := by
  unfold parsePolicyClauses at h
  cases hw : clauseWhen? clauses with
  | none =>
      simp [hw] at h
  | some trigger =>
      cases hp : clauseOnPass? clauses with
      | none =>
          simp [hw, hp] at h
      | some onPass =>
          cases hf : clauseOnFail? clauses with
          | none =>
              simp [hw, hp, hf] at h
          | some onFail =>
              rw [parse_policy_success_eq id clauses policy trigger onPass onFail hw hp hf h]

theorem parse_policy_preserves_description
    (id : String)
    (clauses : List PolicyClause)
    (policy : PolicyAst)
    (h : parsePolicyClauses id clauses = Except.ok policy) :
    policy.description = clauseDescription clauses := by
  unfold parsePolicyClauses at h
  cases hw : clauseWhen? clauses with
  | none =>
      simp [hw] at h
  | some trigger =>
      cases hp : clauseOnPass? clauses with
      | none =>
          simp [hw, hp] at h
      | some onPass =>
          cases hf : clauseOnFail? clauses with
          | none =>
              simp [hw, hp, hf] at h
          | some onFail =>
              rw [parse_policy_success_eq id clauses policy trigger onPass onFail hw hp hf h]

theorem parse_policy_preserves_trigger
    (id : String)
    (clauses : List PolicyClause)
    (policy : PolicyAst)
    (trigger : TriggerAst)
    (htrigger : clauseWhen? clauses = some trigger)
    (h : parsePolicyClauses id clauses = Except.ok policy) :
    policy.trigger = trigger := by
  unfold parsePolicyClauses at h
  cases hp : clauseOnPass? clauses with
  | none =>
      simp [htrigger, hp] at h
  | some onPass =>
      cases hf : clauseOnFail? clauses with
      | none =>
          simp [htrigger, hp, hf] at h
      | some onFail =>
          rw [parse_policy_success_eq id clauses policy trigger onPass onFail htrigger hp hf h]

theorem parse_policy_preserves_requirements
    (id : String)
    (clauses : List PolicyClause)
    (policy : PolicyAst)
    (h : parsePolicyClauses id clauses = Except.ok policy) :
    policy.requirements = clauseRequirements clauses := by
  unfold parsePolicyClauses at h
  cases hw : clauseWhen? clauses with
  | none =>
      simp [hw] at h
  | some trigger =>
      cases hp : clauseOnPass? clauses with
      | none =>
          simp [hw, hp] at h
      | some onPass =>
          cases hf : clauseOnFail? clauses with
          | none =>
              simp [hw, hp, hf] at h
          | some onFail =>
              rw [parse_policy_success_eq id clauses policy trigger onPass onFail hw hp hf h]

theorem parse_policy_preserves_effects
    (id : String)
    (clauses : List PolicyClause)
    (policy : PolicyAst)
    (h : parsePolicyClauses id clauses = Except.ok policy) :
    policy.onPass = (clauseOnPass? clauses).getD .block
      ∧ policy.onFail = (clauseOnFail? clauses).getD .block := by
  unfold parsePolicyClauses at h
  cases hw : clauseWhen? clauses with
  | none =>
      simp [hw] at h
  | some trigger =>
      cases hp : clauseOnPass? clauses with
      | none =>
          simp [hw, hp] at h
      | some onPass =>
          cases hf : clauseOnFail? clauses with
          | none =>
              simp [hw, hp, hf] at h
          | some onFail =>
              rw [parse_policy_success_eq id clauses policy trigger onPass onFail hw hp hf h]
              simp

theorem parse_rejects_missing_when (id : String) (clauses : List PolicyClause)
    (h : clauseWhen? clauses = none) :
    parsePolicyClauses id clauses = Except.error .missingWhen := by
  unfold parsePolicyClauses
  simp [h]
  rfl

theorem parse_rejects_missing_on_pass (id : String) (clauses : List PolicyClause) (trigger : TriggerAst)
    (htrigger : clauseWhen? clauses = some trigger)
    (hpass : clauseOnPass? clauses = none) :
    parsePolicyClauses id clauses = Except.error .missingOnPass := by
  unfold parsePolicyClauses
  simp [htrigger, hpass]
  rfl

theorem parse_rejects_missing_on_fail
    (id : String)
    (clauses : List PolicyClause)
    (trigger : TriggerAst)
    (onPass : Effect)
    (htrigger : clauseWhen? clauses = some trigger)
    (hpass : clauseOnPass? clauses = some onPass)
    (hfail : clauseOnFail? clauses = none) :
    parsePolicyClauses id clauses = Except.error .missingOnFail := by
  unfold parsePolicyClauses
  simp [htrigger, hpass, hfail]
  rfl

theorem parse_success_produces_well_formed_ast
    (id : String)
    (clauses : List PolicyClause)
    (policy : PolicyAst)
    (h : parsePolicyClauses id clauses = Except.ok policy) :
    clauseWhen? clauses = some policy.trigger
      ∧ clauseOnPass? clauses = some policy.onPass
      ∧ clauseOnFail? clauses = some policy.onFail := by
  unfold parsePolicyClauses at h
  cases hw : clauseWhen? clauses with
  | none =>
      simp [hw] at h
  | some trigger =>
      cases hp : clauseOnPass? clauses with
      | none =>
          simp [hw, hp] at h
      | some onPass =>
          cases hf : clauseOnFail? clauses with
          | none =>
              simp [hw, hp, hf] at h
          | some onFail =>
              rw [parse_policy_success_eq id clauses policy trigger onPass onFail hw hp hf h]
              simp

end SenSysFormal
