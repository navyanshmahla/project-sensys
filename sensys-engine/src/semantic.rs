use crate::ast::{
    FieldDeclAst, SenSysFileAst, OperandAst, PolicyAst, PredicateAst, RequirementAst, ScopeAst,
    SourceSpan, ToolDeclAst, TypeAst,
};
use crate::syntax::{SourcePredicateOp, SourceQuantifier};
use crate::value::JsonValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum SemanticError {
    DuplicateDeclaration {
        kind: &'static str,
        name: String,
        span: SourceSpan,
    },
    UnknownTool {
        name: String,
        span: SourceSpan,
    },
    UnknownAgent {
        name: String,
        span: SourceSpan,
    },
    UnknownPathRoot {
        root: String,
        span: SourceSpan,
    },
    UnknownPathField {
        path: String,
        segment: String,
        span: SourceSpan,
    },
    InvalidPath {
        path: String,
        reason: String,
        span: SourceSpan,
    },
    InvalidOperatorForTypes {
        op: SourcePredicateOp,
        left: ValueType,
        right: ValueType,
        span: SourceSpan,
    },
    MissingPredicateRightOperand {
        op: SourcePredicateOp,
        span: SourceSpan,
    },
    UnexpectedPredicateRightOperand {
        op: SourcePredicateOp,
        span: SourceSpan,
    },
    InvalidUnaryPredicate {
        op: SourcePredicateOp,
        span: SourceSpan,
    },
    InvalidCountCompare {
        span: SourceSpan,
        actual: ValueType,
    },
}

impl SemanticError {
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::DuplicateDeclaration { span, .. }
            | Self::UnknownTool { span, .. }
            | Self::UnknownAgent { span, .. }
            | Self::UnknownPathRoot { span, .. }
            | Self::UnknownPathField { span, .. }
            | Self::InvalidPath { span, .. }
            | Self::InvalidOperatorForTypes { span, .. }
            | Self::MissingPredicateRightOperand { span, .. }
            | Self::UnexpectedPredicateRightOperand { span, .. }
            | Self::InvalidUnaryPredicate { span, .. }
            | Self::InvalidCountCompare { span, .. } => *span,
        }
    }
}

impl fmt::Display for SemanticError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateDeclaration { kind, name, .. } => {
                write!(f, "duplicate {kind} declaration `{name}`")
            }
            Self::UnknownTool { name, .. } => write!(f, "unknown tool `{name}`"),
            Self::UnknownAgent { name, .. } => write!(f, "unknown agent `{name}`"),
            Self::UnknownPathRoot { root, .. } => write!(f, "unknown path root `{root}`"),
            Self::UnknownPathField { path, segment, .. } => {
                write!(f, "unknown field `{segment}` in path `{path}`")
            }
            Self::InvalidPath { path, reason, .. } => write!(f, "invalid path `{path}`: {reason}"),
            Self::InvalidOperatorForTypes {
                op, left, right, ..
            } => {
                write!(f, "operator {op:?} is invalid for {left} and {right}")
            }
            Self::MissingPredicateRightOperand { op, .. } => {
                write!(f, "predicate operator {op:?} requires a right operand")
            }
            Self::UnexpectedPredicateRightOperand { op, .. } => {
                write!(
                    f,
                    "predicate operator {op:?} does not accept a right operand"
                )
            }
            Self::InvalidUnaryPredicate { op, .. } => {
                write!(f, "predicate operator {op:?} requires a path operand")
            }
            Self::InvalidCountCompare { actual, .. } => {
                write!(f, "count comparison requires a number, got {actual}")
            }
        }
    }
}

impl std::error::Error for SemanticError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueType {
    String,
    Number,
    Boolean,
    Null,
    Any,
    Array(Box<ValueType>),
    Object(BTreeMap<String, ValueType>),
}

impl fmt::Display for ValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::String => write!(f, "string"),
            Self::Number => write!(f, "number"),
            Self::Boolean => write!(f, "boolean"),
            Self::Null => write!(f, "null"),
            Self::Any => write!(f, "any"),
            Self::Array(item) => write!(f, "array<{item}>"),
            Self::Object(_) => write!(f, "object"),
        }
    }
}

pub fn validate_sensys_file_ast(ast: &SenSysFileAst) -> Result<(), SemanticError> {
    let symbols = Symbols::build(ast)?;

    for policy in &ast.policies {
        validate_policy(policy, &symbols)?;
    }

    Ok(())
}

#[derive(Debug)]
struct Symbols {
    tools: BTreeMap<String, ToolSymbol>,
    env: BTreeMap<String, ValueType>,
    agents: BTreeSet<String>,
}

#[derive(Debug)]
struct ToolSymbol {
    args: BTreeMap<String, ValueType>,
    result: BTreeMap<String, ValueType>,
}

impl Symbols {
    fn build(ast: &SenSysFileAst) -> Result<Self, SemanticError> {
        let mut tools = BTreeMap::new();
        for tool in &ast.tools {
            if tools.contains_key(&tool.name) {
                return Err(SemanticError::DuplicateDeclaration {
                    kind: "tool",
                    name: tool.name.clone(),
                    span: tool.span,
                });
            }
            tools.insert(tool.name.clone(), build_tool_symbol(tool)?);
        }

        let env = if let Some(env) = &ast.env {
            field_table(&env.fields, "env field")?
        } else {
            BTreeMap::new()
        };

        let mut agents = BTreeSet::new();
        if let Some(decl) = &ast.agents {
            for agent_id in &decl.agent_ids {
                if !agents.insert(agent_id.clone()) {
                    return Err(SemanticError::DuplicateDeclaration {
                        kind: "agent",
                        name: agent_id.clone(),
                        span: decl.span,
                    });
                }
            }
        }

        let mut policy_ids = BTreeSet::new();
        for policy in &ast.policies {
            if !policy_ids.insert(policy.id.clone()) {
                return Err(SemanticError::DuplicateDeclaration {
                    kind: "policy",
                    name: policy.id.clone(),
                    span: policy.span,
                });
            }

            let mut requirement_ids = BTreeSet::new();
            for requirement in &policy.requirements {
                if let Some(id) = &requirement.id {
                    if !requirement_ids.insert(id.clone()) {
                        return Err(SemanticError::DuplicateDeclaration {
                            kind: "requirement",
                            name: id.clone(),
                            span: requirement.span,
                        });
                    }
                }
            }
        }

        Ok(Self { tools, env, agents })
    }
}

fn build_tool_symbol(tool: &ToolDeclAst) -> Result<ToolSymbol, SemanticError> {
    Ok(ToolSymbol {
        args: field_table(&tool.args, "tool arg")?,
        result: field_table(&tool.result, "tool result")?,
    })
}

fn field_table(
    fields: &[FieldDeclAst],
    duplicate_kind: &'static str,
) -> Result<BTreeMap<String, ValueType>, SemanticError> {
    let mut table = BTreeMap::new();

    for field in fields {
        validate_type_fields(&field.ty)?;
        if table
            .insert(field.name.clone(), value_type_from_ast(&field.ty))
            .is_some()
        {
            return Err(SemanticError::DuplicateDeclaration {
                kind: duplicate_kind,
                name: field.name.clone(),
                span: field.span,
            });
        }
    }

    Ok(table)
}

fn validate_type_fields(ty: &TypeAst) -> Result<(), SemanticError> {
    match ty {
        TypeAst::Array { items, .. } => validate_type_fields(items),
        TypeAst::Object { fields, .. } => {
            let _ = field_table(fields, "object field")?;
            Ok(())
        }
        TypeAst::String { .. }
        | TypeAst::Number { .. }
        | TypeAst::Boolean { .. }
        | TypeAst::Null { .. }
        | TypeAst::Any { .. } => Ok(()),
    }
}

fn value_type_from_ast(ty: &TypeAst) -> ValueType {
    match ty {
        TypeAst::String { .. } => ValueType::String,
        TypeAst::Number { .. } => ValueType::Number,
        TypeAst::Boolean { .. } => ValueType::Boolean,
        TypeAst::Null { .. } => ValueType::Null,
        TypeAst::Any { .. } => ValueType::Any,
        TypeAst::Array { items, .. } => ValueType::Array(Box::new(value_type_from_ast(items))),
        TypeAst::Object { fields, .. } => {
            let mut table = BTreeMap::new();
            for field in fields {
                table.insert(field.name.clone(), value_type_from_ast(&field.ty));
            }
            ValueType::Object(table)
        }
    }
}

fn validate_policy(policy: &PolicyAst, symbols: &Symbols) -> Result<(), SemanticError> {
    if !symbols.tools.contains_key(&policy.when.tool) {
        return Err(SemanticError::UnknownTool {
            name: policy.when.tool.clone(),
            span: policy.when.span,
        });
    }

    let trigger_tool = symbols.tools.get(&policy.when.tool).unwrap();
    let trigger_context = ValidationContext {
        symbols,
        event_tool: trigger_tool,
        candidate_tool: None,
    };
    for predicate in &policy.when.where_clauses {
        validate_predicate(predicate, &trigger_context)?;
    }

    for requirement in &policy.requirements {
        validate_requirement(requirement, trigger_tool, symbols)?;
    }

    Ok(())
}

fn validate_requirement(
    requirement: &RequirementAst,
    event_tool: &ToolSymbol,
    symbols: &Symbols,
) -> Result<(), SemanticError> {
    let Some(candidate_tool) = symbols.tools.get(&requirement.match_.tool) else {
        return Err(SemanticError::UnknownTool {
            name: requirement.match_.tool.clone(),
            span: requirement.match_.span,
        });
    };

    validate_scope(&requirement.scope)?;
    validate_agent_filter(requirement, symbols)?;

    let context = ValidationContext {
        symbols,
        event_tool,
        candidate_tool: Some(candidate_tool),
    };

    for predicate in &requirement.where_clauses {
        validate_predicate(predicate, &context)?;
    }

    if requirement.quantifier == SourceQuantifier::Count {
        let compare = requirement.count_compare.as_ref().ok_or_else(|| {
            SemanticError::InvalidCountCompare {
                span: requirement.span,
                actual: ValueType::Null,
            }
        })?;
        let ty = infer_operand_type(&compare.right, &context)?;
        if ty != ValueType::Number {
            return Err(SemanticError::InvalidCountCompare {
                span: compare.span,
                actual: ty,
            });
        }
    }

    Ok(())
}

fn validate_scope(scope: &ScopeAst) -> Result<(), SemanticError> {
    let (anchor, span) = match scope {
        ScopeAst::Before { anchor, span }
        | ScopeAst::WithinSteps { anchor, span, .. }
        | ScopeAst::WithinTime { anchor, span, .. } => (anchor, span),
    };

    if anchor == "event.step" || anchor == "event.metadata.timestamp" {
        Ok(())
    } else {
        Err(SemanticError::InvalidPath {
            path: anchor.clone(),
            reason: "unsupported scope anchor".to_string(),
            span: *span,
        })
    }
}

fn validate_agent_filter(
    requirement: &RequirementAst,
    symbols: &Symbols,
) -> Result<(), SemanticError> {
    if let Some(agent_ids) = &requirement.agents {
        for agent_id in agent_ids {
            if !symbols.agents.contains(agent_id) {
                return Err(SemanticError::UnknownAgent {
                    name: agent_id.clone(),
                    span: requirement.span,
                });
            }
        }
    }
    Ok(())
}

struct ValidationContext<'a> {
    symbols: &'a Symbols,
    event_tool: &'a ToolSymbol,
    candidate_tool: Option<&'a ToolSymbol>,
}

fn validate_predicate(
    predicate: &PredicateAst,
    context: &ValidationContext<'_>,
) -> Result<(), SemanticError> {
    let left = infer_operand_type(&predicate.left, context)?;

    if is_unary_predicate(predicate.op) {
        if predicate.right.is_some() {
            return Err(SemanticError::UnexpectedPredicateRightOperand {
                op: predicate.op,
                span: predicate.span,
            });
        }
        if !matches!(predicate.left, OperandAst::Path { .. }) {
            return Err(SemanticError::InvalidUnaryPredicate {
                op: predicate.op,
                span: predicate.span,
            });
        }
        return Ok(());
    }

    let right_operand =
        predicate
            .right
            .as_ref()
            .ok_or_else(|| SemanticError::MissingPredicateRightOperand {
                op: predicate.op,
                span: predicate.span,
            })?;
    let right = infer_operand_type(right_operand, context)?;

    match predicate.op {
        SourcePredicateOp::Eq | SourcePredicateOp::Neq => {
            if compatible_for_equality(&left, &right) {
                Ok(())
            } else {
                Err(SemanticError::InvalidOperatorForTypes {
                    op: predicate.op,
                    left,
                    right,
                    span: predicate.span,
                })
            }
        }
        SourcePredicateOp::Gt
        | SourcePredicateOp::Gte
        | SourcePredicateOp::Lt
        | SourcePredicateOp::Lte => {
            if left == ValueType::Number && right == ValueType::Number {
                Ok(())
            } else {
                Err(SemanticError::InvalidOperatorForTypes {
                    op: predicate.op,
                    left,
                    right,
                    span: predicate.span,
                })
            }
        }
        SourcePredicateOp::In | SourcePredicateOp::NotIn => {
            if let ValueType::Array(item) = &right {
                if compatible_for_equality(&left, item) {
                    Ok(())
                } else {
                    Err(SemanticError::InvalidOperatorForTypes {
                        op: predicate.op,
                        left,
                        right,
                        span: predicate.span,
                    })
                }
            } else {
                Err(SemanticError::InvalidOperatorForTypes {
                    op: predicate.op,
                    left,
                    right,
                    span: predicate.span,
                })
            }
        }
        SourcePredicateOp::Exists | SourcePredicateOp::NotExists => unreachable!(),
    }
}

fn infer_operand_type(
    operand: &OperandAst,
    context: &ValidationContext<'_>,
) -> Result<ValueType, SemanticError> {
    match operand {
        OperandAst::Path { path, span } => resolve_path(path, *span, context),
        OperandAst::Const { value, .. } => Ok(value_type_from_json(value)),
    }
}

fn value_type_from_json(value: &JsonValue) -> ValueType {
    match value {
        JsonValue::String(_) => ValueType::String,
        JsonValue::Number(_) => ValueType::Number,
        JsonValue::Bool(_) => ValueType::Boolean,
        JsonValue::Null => ValueType::Null,
        JsonValue::Array(values) => {
            let mut iter = values.iter();
            let Some(first) = iter.next() else {
                return ValueType::Array(Box::new(ValueType::Any));
            };
            let first_ty = value_type_from_json(first);
            if iter.all(|value| value_type_from_json(value) == first_ty) {
                ValueType::Array(Box::new(first_ty))
            } else {
                ValueType::Array(Box::new(ValueType::Any))
            }
        }
        JsonValue::Object(fields) => ValueType::Object(
            fields
                .iter()
                .map(|(name, value)| (name.clone(), value_type_from_json(value)))
                .collect(),
        ),
    }
}

fn resolve_path(
    path: &str,
    span: SourceSpan,
    context: &ValidationContext<'_>,
) -> Result<ValueType, SemanticError> {
    let parts = path.split('.').collect::<Vec<_>>();
    if parts.is_empty() || parts[0].is_empty() {
        return Err(SemanticError::InvalidPath {
            path: path.to_string(),
            reason: "empty path".to_string(),
            span,
        });
    }

    match parts[0] {
        "event" => resolve_tool_path(path, span, context.event_tool, &parts[1..], true),
        "candidate" => {
            let Some(candidate_tool) = context.candidate_tool else {
                return Err(SemanticError::InvalidPath {
                    path: path.to_string(),
                    reason: "`candidate` is only available inside requirements".to_string(),
                    span,
                });
            };
            resolve_tool_path(path, span, candidate_tool, &parts[1..], false)
        }
        "env" => resolve_field_path(path, span, &context.symbols.env, &parts[1..]),
        root => Err(SemanticError::UnknownPathRoot {
            root: root.to_string(),
            span,
        }),
    }
}

fn resolve_tool_path(
    path: &str,
    span: SourceSpan,
    tool: &ToolSymbol,
    parts: &[&str],
    is_event: bool,
) -> Result<ValueType, SemanticError> {
    let Some(head) = parts.first() else {
        return Err(SemanticError::InvalidPath {
            path: path.to_string(),
            reason: "tool-call path requires a field".to_string(),
            span,
        });
    };

    match *head {
        "args" => resolve_field_path(path, span, &tool.args, &parts[1..]),
        "result" if is_event => Err(SemanticError::InvalidPath {
            path: path.to_string(),
            reason: "`event.result` is unavailable for proposed tool-call triggers".to_string(),
            span,
        }),
        "result" => resolve_field_path(path, span, &tool.result, &parts[1..]),
        "step" if parts.len() == 1 => Ok(ValueType::Number),
        "tool" | "status" if parts.len() == 1 => Ok(ValueType::String),
        "metadata" => resolve_metadata_path(path, span, &parts[1..]),
        segment => Err(SemanticError::UnknownPathField {
            path: path.to_string(),
            segment: segment.to_string(),
            span,
        }),
    }
}

fn resolve_metadata_path(
    path: &str,
    span: SourceSpan,
    parts: &[&str],
) -> Result<ValueType, SemanticError> {
    if parts.len() != 1 {
        return Err(SemanticError::InvalidPath {
            path: path.to_string(),
            reason: "metadata paths must be one field deep".to_string(),
            span,
        });
    }

    match parts[0] {
        "agent_id" | "run_id" | "timestamp" => Ok(ValueType::String),
        segment => Err(SemanticError::UnknownPathField {
            path: path.to_string(),
            segment: segment.to_string(),
            span,
        }),
    }
}

fn resolve_field_path(
    path: &str,
    span: SourceSpan,
    fields: &BTreeMap<String, ValueType>,
    parts: &[&str],
) -> Result<ValueType, SemanticError> {
    let Some(head) = parts.first() else {
        return Err(SemanticError::InvalidPath {
            path: path.to_string(),
            reason: "path must reference a field".to_string(),
            span,
        });
    };

    let mut ty = fields
        .get(*head)
        .cloned()
        .ok_or_else(|| SemanticError::UnknownPathField {
            path: path.to_string(),
            segment: (*head).to_string(),
            span,
        })?;

    for segment in &parts[1..] {
        match ty {
            ValueType::Object(ref nested) => {
                ty = nested.get(*segment).cloned().ok_or_else(|| {
                    SemanticError::UnknownPathField {
                        path: path.to_string(),
                        segment: (*segment).to_string(),
                        span,
                    }
                })?;
            }
            ValueType::Any => return Ok(ValueType::Any),
            _ => {
                return Err(SemanticError::InvalidPath {
                    path: path.to_string(),
                    reason: format!("cannot access field `{segment}` on {ty}"),
                    span,
                });
            }
        }
    }

    Ok(ty)
}

fn compatible_for_equality(left: &ValueType, right: &ValueType) -> bool {
    left == right || matches!(left, ValueType::Any) || matches!(right, ValueType::Any)
}

fn is_unary_predicate(op: SourcePredicateOp) -> bool {
    matches!(op, SourcePredicateOp::Exists | SourcePredicateOp::NotExists)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_sensys;

    fn valid_source() -> &'static str {
        r#"
        tool send_refund {
          args {
            case_id: string
            customer_id: string
            amount: number
            verification_id: string?
          }
          result { refund_id: string }
        }

        tool verify_refund_candidate {
          args {
            case_id: string
            customer_id: string
          }
          result {
            eligible: boolean
            verification_id: string
          }
        }

        env { max_refund_amount: number }

        agents { support_agent compliance_agent }

        policy refund_requires_verification {
          when send_refund proposed
          require exists before event.step {
            agents ["support_agent", "compliance_agent"]
            match verify_refund_candidate completed
            where candidate.args.case_id == event.args.case_id
            where candidate.args.customer_id == event.args.customer_id
            where candidate.result.eligible == true
            where candidate.result.verification_id == event.args.verification_id
            where event.args.amount <= env.max_refund_amount
          }
          on pass allow
          on fail block
        }
        "#
    }

    fn validate(source: &str) -> Result<(), SemanticError> {
        let ast = parse_sensys(source).unwrap();
        validate_sensys_file_ast(&ast)
    }

    #[test]
    fn accepts_valid_full_contract() {
        validate(valid_source()).unwrap();
    }

    #[test]
    fn rejects_unknown_trigger_tool() {
        let err = validate(
            r#"
            tool verify_refund_candidate { args {} result {} }
            policy bad {
              when send_refund proposed
              require exists before event.step {
                match verify_refund_candidate completed
              }
              on pass allow
              on fail block
            }
            "#,
        )
        .unwrap_err();

        assert!(matches!(err, SemanticError::UnknownTool { name, .. } if name == "send_refund"));
    }

    #[test]
    fn rejects_unknown_matched_tool() {
        let err = validate(
            r#"
            tool send_refund { args {} result {} }
            policy bad {
              when send_refund proposed
              require exists before event.step {
                match verify_refund_candidate completed
              }
              on pass allow
              on fail block
            }
            "#,
        )
        .unwrap_err();

        assert!(
            matches!(err, SemanticError::UnknownTool { name, .. } if name == "verify_refund_candidate")
        );
    }

    #[test]
    fn rejects_candidate_result_typo() {
        let err = validate(
            &valid_source().replace("candidate.result.eligible", "candidate.result.elgible"),
        )
        .unwrap_err();

        assert!(
            matches!(err, SemanticError::UnknownPathField { segment, .. } if segment == "elgible")
        );
    }

    #[test]
    fn rejects_event_arg_typo() {
        let err = validate(&valid_source().replace("event.args.case_id", "event.args.caseid"))
            .unwrap_err();

        assert!(
            matches!(err, SemanticError::UnknownPathField { segment, .. } if segment == "caseid")
        );
    }

    #[test]
    fn rejects_unknown_env_field() {
        let err =
            validate(&valid_source().replace("env.max_refund_amount", "env.max_refnud_amount"))
                .unwrap_err();

        assert!(
            matches!(err, SemanticError::UnknownPathField { segment, .. } if segment == "max_refnud_amount")
        );
    }

    #[test]
    fn rejects_unknown_agent() {
        let err = validate(&valid_source().replace(
            "agents [\"support_agent\", \"compliance_agent\"]",
            "agents [\"support_agent\", \"compliance_agnet\"]",
        ))
        .unwrap_err();

        assert!(
            matches!(err, SemanticError::UnknownAgent { name, .. } if name == "compliance_agnet")
        );
    }

    #[test]
    fn rejects_duplicate_tool_names() {
        let err = validate(
            r#"
            tool send_refund { args {} result {} }
            tool send_refund { args {} result {} }
            "#,
        )
        .unwrap_err();

        assert!(matches!(
            err,
            SemanticError::DuplicateDeclaration { kind: "tool", .. }
        ));
    }

    #[test]
    fn rejects_duplicate_policy_ids() {
        let err = validate(
            r#"
            tool send_refund { args {} result {} }
            policy p { when send_refund proposed on pass allow on fail block }
            policy p { when send_refund proposed on pass allow on fail block }
            "#,
        )
        .unwrap_err();

        assert!(matches!(
            err,
            SemanticError::DuplicateDeclaration { kind: "policy", .. }
        ));
    }

    #[test]
    fn rejects_duplicate_tool_arg_fields() {
        let err = validate(
            r#"
            tool send_refund {
              args { amount: number amount: number }
              result {}
            }
            "#,
        )
        .unwrap_err();

        assert!(matches!(
            err,
            SemanticError::DuplicateDeclaration {
                kind: "tool arg",
                ..
            }
        ));
    }

    #[test]
    fn rejects_ordering_string_constant_against_number_path() {
        let err = validate(&valid_source().replace(
            "event.args.amount <= env.max_refund_amount",
            "event.args.amount > \"500\"",
        ))
        .unwrap_err();

        assert!(matches!(
            err,
            SemanticError::InvalidOperatorForTypes {
                op: SourcePredicateOp::Gt,
                ..
            }
        ));
    }

    #[test]
    fn rejects_ordering_boolean_values() {
        let err = validate(&valid_source().replace(
            "candidate.result.eligible == true",
            "candidate.result.eligible > true",
        ))
        .unwrap_err();

        assert!(matches!(
            err,
            SemanticError::InvalidOperatorForTypes {
                op: SourcePredicateOp::Gt,
                ..
            }
        ));
    }

    #[test]
    fn rejects_boolean_string_equality() {
        let err = validate(&valid_source().replace(
            "candidate.result.eligible == true",
            "candidate.result.eligible == \"true\"",
        ))
        .unwrap_err();

        assert!(matches!(
            err,
            SemanticError::InvalidOperatorForTypes {
                op: SourcePredicateOp::Eq,
                ..
            }
        ));
    }

    #[test]
    fn rejects_event_result_for_proposed_trigger() {
        let err = validate(&valid_source().replace(
            "event.args.amount <= env.max_refund_amount",
            "event.result.refund_id exists",
        ))
        .unwrap_err();

        assert!(
            matches!(err, SemanticError::InvalidPath { path, .. } if path == "event.result.refund_id")
        );
    }

    #[test]
    fn rejects_count_compare_with_non_number_rhs() {
        let err = validate(
            r#"
            tool login { args {} result {} }
            tool login_attempt { args {} result { success: boolean } }
            policy p {
              when login proposed
              require count before event.step < "5" {
                match login_attempt completed
                where candidate.result.success == false
              }
              on pass allow
              on fail block
            }
            "#,
        )
        .unwrap_err();

        assert!(matches!(err, SemanticError::InvalidCountCompare { .. }));
    }
}
