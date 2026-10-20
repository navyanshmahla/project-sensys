import SenSysFormal.Ast

namespace SenSysFormal

inductive ValidateError where
  | unknownTool : String -> ValidateError
  | unknownAgent : String -> ValidateError
  | unknownPath : String -> ValidateError
  | badPredicateTypes : PredicateOp -> Ty -> Ty -> ValidateError
  | duplicateDeclaration : String -> ValidateError
deriving DecidableEq, Repr

structure Symbols where
  tools : List ToolSchemaAst
  env : List (String × Ty)
  agents : List String
deriving DecidableEq, Repr

def tool? (symbols : Symbols) (tool : String) : Option ToolSchemaAst :=
  symbols.tools.find? (fun schema => schema.name = tool)

def toolExists (symbols : Symbols) (tool : String) : Bool :=
  (tool? symbols tool).isSome

def agentExists (symbols : Symbols) (agent : String) : Bool :=
  contains agent symbols.agents

def inferConstType : Val -> Ty := Val.ty

def resolvePath (symbols : Symbols) (eventTool candidateTool : ToolSchemaAst) (path : String) :
    Option Ty :=
  if path = "event.step" then
    some .number
  else if path = "candidate.metadata.agent_id" then
    some .string
  else
    match path.splitOn "." with
    | ["event", "args", field] => lookup? field eventTool.args
    | ["candidate", "args", field] => lookup? field candidateTool.args
    | ["candidate", "result", field] => lookup? field candidateTool.result
    | ["env", field] => lookup? field symbols.env
    | _ => none

def inferOperandType
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (operand : OperandAst) : Option Ty :=
  match operand with
  | .const value => some (inferConstType value)
  | .path path => resolvePath symbols eventTool candidateTool path

def predicateTypesValid (op : PredicateOp) (left right : Ty) : Bool :=
  match op with
  | .eq | .neq => typeCompatible left right
  | .gt | .gte | .lt | .lte => left = .number && right = .number
  | .inList | .notInList =>
      match right with
      | .array item => typeCompatible left item
      | _ => false
  | .exists | .notExists => true

def operandResolves
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (operand : OperandAst) : Bool :=
  (inferOperandType symbols eventTool candidateTool operand).isSome

def predicatePathsResolve
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (predicate : PredicateAst) : Bool :=
  operandResolves symbols eventTool candidateTool predicate.left
    && match predicate.right with
       | none => true
       | some right => operandResolves symbols eventTool candidateTool right

def predicateTypechecks
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (predicate : PredicateAst) : Bool :=
  match inferOperandType symbols eventTool candidateTool predicate.left with
  | none => false
  | some leftTy =>
      match predicate.op, predicate.right with
      | .exists, none => true
      | .notExists, none => true
      | .exists, some _ => false
      | .notExists, some _ => false
      | _, none => false
      | _, some right =>
          match inferOperandType symbols eventTool candidateTool right with
          | none => false
          | some rightTy => predicateTypesValid predicate.op leftTy rightTy

def validatePredicate
    (symbols : Symbols)
    (eventTool candidateTool : ToolSchemaAst)
    (predicate : PredicateAst) : Except ValidateError Unit :=
  if predicateTypechecks symbols eventTool candidateTool predicate then
    Except.ok ()
  else
    Except.error (.badPredicateTypes predicate.op .any .any)

def requirementToolsExist (symbols : Symbols) (policy : PolicyAst) (requirement : RequirementAst) :
    Bool :=
  toolExists symbols policy.trigger.tool && toolExists symbols requirement.patternTool

def validateRequirement
    (symbols : Symbols)
    (eventTool : ToolSchemaAst)
    (requirement : RequirementAst) : Except ValidateError Unit := do
  let some candidateTool := tool? symbols requirement.patternTool
    | throw (.unknownTool requirement.patternTool)
  match requirement.agentIds with
  | none => pure ()
  | some agents =>
      for agent in agents do
        if agentExists symbols agent then pure () else throw (.unknownAgent agent)
  for predicate in requirement.predicates do
    validatePredicate symbols eventTool candidateTool predicate

def validatePolicy (symbols : Symbols) (policy : PolicyAst) : Except ValidateError Unit := do
  let some eventTool := tool? symbols policy.trigger.tool
    | throw (.unknownTool policy.trigger.tool)
  for requirement in policy.requirements do
    validateRequirement symbols eventTool requirement

def validateBundle (bundle : BundleAst) : Except ValidateError Unit := do
  let symbols : Symbols := { tools := bundle.tools, env := bundle.env.fields, agents := bundle.agents }
  for policy in bundle.policies do
    validatePolicy symbols policy

end SenSysFormal
