import SenSysFormal.Ast

namespace SenSysFormal

inductive ToolSection where
  | args
  | result
deriving DecidableEq, Repr

inductive PolicyClause where
  | description : String -> PolicyClause
  | when : String -> Status -> PolicyClause
  | require : RequirementAst -> PolicyClause
  | onPass : Effect -> PolicyClause
  | onFail : Effect -> PolicyClause
deriving Repr

inductive TopLevelToken where
  | toolDecl : String -> List (String × Ty) -> List (String × Ty) -> TopLevelToken
  | envDecl : List (String × Ty) -> TopLevelToken
  | agentsDecl : List String -> TopLevelToken
  | policyDecl : String -> List PolicyClause -> TopLevelToken
deriving Repr

inductive ParseError where
  | missingWhen : ParseError
  | missingOnPass : ParseError
  | missingOnFail : ParseError
  | duplicateEnv : ParseError
  | duplicateAgents : ParseError
deriving DecidableEq, Repr

def parseToolToken : TopLevelToken -> Option ToolSchemaAst
  | .toolDecl name args result => some { name := name, args := args, result := result }
  | _ => none

def parseEnvToken : TopLevelToken -> Option EnvAst
  | .envDecl fields => some { fields := fields }
  | _ => none

def parseAgentsToken : TopLevelToken -> Option (List String)
  | .agentsDecl agents => some agents
  | _ => none

def clauseDescription : List PolicyClause -> String
  | [] => ""
  | .description value :: _ => value
  | _ :: rest => clauseDescription rest

def clauseWhen? : List PolicyClause -> Option TriggerAst
  | [] => none
  | .when tool status :: _ => some { tool := tool, status := status }
  | _ :: rest => clauseWhen? rest

def clauseRequirements : List PolicyClause -> List RequirementAst
  | [] => []
  | .require requirement :: rest => requirement :: clauseRequirements rest
  | _ :: rest => clauseRequirements rest

def clauseOnPass? : List PolicyClause -> Option Effect
  | [] => none
  | .onPass effect :: _ => some effect
  | _ :: rest => clauseOnPass? rest

def clauseOnFail? : List PolicyClause -> Option Effect
  | [] => none
  | .onFail effect :: _ => some effect
  | _ :: rest => clauseOnFail? rest

def parsePolicyClauses (id : String) (clauses : List PolicyClause) :
    Except ParseError PolicyAst := do
  let some trigger := clauseWhen? clauses | throw .missingWhen
  let some onPass := clauseOnPass? clauses | throw .missingOnPass
  let some onFail := clauseOnFail? clauses | throw .missingOnFail
  pure {
    id := id
    description := clauseDescription clauses
    trigger := trigger
    requirements := clauseRequirements clauses
    onPass := onPass
    onFail := onFail
  }

def parsePolicyToken : TopLevelToken -> Except ParseError (Option PolicyAst)
  | .policyDecl id clauses => do
      let policy <- parsePolicyClauses id clauses
      pure (some policy)
  | _ => pure none

def collectTools : List TopLevelToken -> List ToolSchemaAst
  | [] => []
  | token :: rest =>
      match parseToolToken token with
      | some tool => tool :: collectTools rest
      | none => collectTools rest

def collectPolicies : List TopLevelToken -> Except ParseError (List PolicyAst)
  | [] => pure []
  | token :: rest => do
      let tail <- collectPolicies rest
      match <- parsePolicyToken token with
      | some policy => pure (policy :: tail)
      | none => pure tail

def collectEnv : List TopLevelToken -> Except ParseError EnvAst
  | [] => pure { fields := [] }
  | .envDecl fields :: rest =>
      match collectEnv rest with
      | .ok { fields := [] } => pure { fields := fields }
      | .ok _ => throw .duplicateEnv
      | .error err => throw err
  | _ :: rest => collectEnv rest

def collectAgents : List TopLevelToken -> Except ParseError (List String)
  | [] => pure []
  | .agentsDecl agents :: rest =>
      match collectAgents rest with
      | .ok [] => pure agents
      | .ok _ => throw .duplicateAgents
      | .error err => throw err
  | _ :: rest => collectAgents rest

def parseTopLevelTokens (tokens : List TopLevelToken) : Except ParseError BundleAst := do
  let env <- collectEnv tokens
  let agents <- collectAgents tokens
  let policies <- collectPolicies tokens
  pure {
    tools := collectTools tokens
    env := env
    agents := agents
    policies := policies
  }

end SenSysFormal
