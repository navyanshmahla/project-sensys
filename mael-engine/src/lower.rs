use crate::ast::{
    CountCompareAstOp, MaelFileAst, OperandAst, PolicyAst, PredicateAst, RequirementAst, ScopeAst,
    SourceSpan,
};
use crate::ir::{
    CountCompareIr, CountCompareOp, EffectAction, EffectIr, PolicyBundleIr, PolicyRuleIr,
    PredicateIr, PredicateOp, Quantifier, RequirementIr, ScopeIr, ToolCallStatus, ToolPatternIr,
    TriggerIr, TriggerStatus,
};
use crate::syntax::{SourceEffect, SourcePredicateOp, SourceQuantifier, SourceStatus};
use crate::value::OperandIr;
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct LoweringContext {
    pub policy_bundle_id: String,
    pub version: String,
    pub environment_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LowerError {
    InvalidTriggerStatus {
        span: SourceSpan,
        status: SourceStatus,
    },
    MissingCountCompare {
        span: SourceSpan,
    },
    UnexpectedCountCompare {
        span: SourceSpan,
    },
    MissingPredicateRightOperand {
        span: SourceSpan,
        op: SourcePredicateOp,
    },
    UnexpectedPredicateRightOperand {
        span: SourceSpan,
        op: SourcePredicateOp,
    },
}

impl LowerError {
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::InvalidTriggerStatus { span, .. }
            | Self::MissingCountCompare { span }
            | Self::UnexpectedCountCompare { span }
            | Self::MissingPredicateRightOperand { span, .. }
            | Self::UnexpectedPredicateRightOperand { span, .. } => *span,
        }
    }
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTriggerStatus { status, .. } => {
                write!(f, "trigger status must be proposed, got {status:?}")
            }
            Self::MissingCountCompare { .. } => {
                write!(f, "count requirements must include a compare clause")
            }
            Self::UnexpectedCountCompare { .. } => {
                write!(
                    f,
                    "non-count requirements must not include a compare clause"
                )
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
        }
    }
}

impl std::error::Error for LowerError {}

pub fn lower_file_ast(
    ast: MaelFileAst,
    ctx: LoweringContext,
) -> Result<PolicyBundleIr, LowerError> {
    let policies = ast
        .policies
        .into_iter()
        .map(lower_policy)
        .collect::<Result<Vec<_>, _>>()?;

    Ok(PolicyBundleIr {
        policy_bundle_id: ctx.policy_bundle_id,
        version: ctx.version,
        environment_id: ctx.environment_id,
        policies,
    })
}

fn lower_policy(policy: PolicyAst) -> Result<PolicyRuleIr, LowerError> {
    if policy.when.status != SourceStatus::Proposed {
        return Err(LowerError::InvalidTriggerStatus {
            span: policy.when.span,
            status: policy.when.status,
        });
    }

    let trigger_where = policy
        .when
        .where_clauses
        .into_iter()
        .map(lower_predicate)
        .collect::<Result<Vec<_>, _>>()?;

    let requirements = policy
        .requirements
        .into_iter()
        .enumerate()
        .map(|(index, requirement)| lower_requirement(requirement, index))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(PolicyRuleIr {
        policy_id: policy.id,
        description: policy
            .description
            .map(|desc| desc.value)
            .unwrap_or_default(),
        trigger: TriggerIr {
            tool: policy.when.tool,
            status: TriggerStatus::Proposed,
            where_: trigger_where,
        },
        requirements,
        effect: EffectIr {
            on_pass: lower_effect(policy.effects.on_pass),
            on_fail: lower_effect(policy.effects.on_fail),
        },
    })
}

fn lower_requirement(
    requirement: RequirementAst,
    index: usize,
) -> Result<RequirementIr, LowerError> {
    if requirement.quantifier == SourceQuantifier::Count && requirement.count_compare.is_none() {
        return Err(LowerError::MissingCountCompare {
            span: requirement.span,
        });
    }

    if requirement.quantifier != SourceQuantifier::Count && requirement.count_compare.is_some() {
        return Err(LowerError::UnexpectedCountCompare {
            span: requirement
                .count_compare
                .as_ref()
                .map(|compare| compare.span)
                .unwrap_or(requirement.span),
        });
    }

    let where_ = requirement
        .where_clauses
        .into_iter()
        .map(lower_predicate)
        .collect::<Result<Vec<_>, _>>()?;

    let compare = requirement
        .count_compare
        .map(lower_count_compare)
        .transpose()?;

    Ok(RequirementIr {
        requirement_id: requirement
            .id
            .unwrap_or_else(|| format!("req_{}", index + 1)),
        quantifier: lower_quantifier(requirement.quantifier),
        scope: lower_scope(requirement.scope),
        agent_ids: requirement.agents,
        pattern: ToolPatternIr {
            tool: requirement.match_.tool,
            status: lower_tool_status(requirement.match_.status),
        },
        where_,
        compare,
    })
}

fn lower_scope(scope: ScopeAst) -> ScopeIr {
    match scope {
        ScopeAst::Before { anchor, .. } => ScopeIr::Before { anchor },
        ScopeAst::WithinSteps { window, anchor, .. } => ScopeIr::WithinSteps { window, anchor },
        ScopeAst::WithinTime { window, anchor, .. } => ScopeIr::WithinTime { window, anchor },
    }
}

fn lower_predicate(predicate: PredicateAst) -> Result<PredicateIr, LowerError> {
    let op = lower_predicate_op(predicate.op);
    let right = predicate.right.map(lower_operand).transpose()?;

    if is_unary_predicate(predicate.op) && right.is_some() {
        return Err(LowerError::UnexpectedPredicateRightOperand {
            span: predicate.span,
            op: predicate.op,
        });
    }

    if !is_unary_predicate(predicate.op) && right.is_none() {
        return Err(LowerError::MissingPredicateRightOperand {
            span: predicate.span,
            op: predicate.op,
        });
    }

    Ok(PredicateIr {
        left: lower_operand(predicate.left)?,
        op,
        right,
    })
}

fn lower_operand(operand: OperandAst) -> Result<OperandIr, LowerError> {
    Ok(match operand {
        OperandAst::Path { path, .. } => OperandIr::path(path),
        OperandAst::Const { value, .. } => OperandIr::constant(value),
    })
}

fn lower_count_compare(compare: crate::ast::CountCompareAst) -> Result<CountCompareIr, LowerError> {
    Ok(CountCompareIr {
        op: match compare.op {
            CountCompareAstOp::Eq => CountCompareOp::Eq,
            CountCompareAstOp::Neq => CountCompareOp::Neq,
            CountCompareAstOp::Gt => CountCompareOp::Gt,
            CountCompareAstOp::Gte => CountCompareOp::Gte,
            CountCompareAstOp::Lt => CountCompareOp::Lt,
            CountCompareAstOp::Lte => CountCompareOp::Lte,
        },
        right: lower_operand(compare.right)?,
    })
}

fn lower_quantifier(quantifier: SourceQuantifier) -> Quantifier {
    match quantifier {
        SourceQuantifier::Exists => Quantifier::Exists,
        SourceQuantifier::None => Quantifier::None,
        SourceQuantifier::Forall => Quantifier::Forall,
        SourceQuantifier::Count => Quantifier::Count,
    }
}

fn lower_tool_status(status: SourceStatus) -> ToolCallStatus {
    match status {
        SourceStatus::Proposed => ToolCallStatus::Proposed,
        SourceStatus::Completed => ToolCallStatus::Completed,
        SourceStatus::Failed => ToolCallStatus::Failed,
    }
}

fn lower_predicate_op(op: SourcePredicateOp) -> PredicateOp {
    match op {
        SourcePredicateOp::Eq => PredicateOp::Eq,
        SourcePredicateOp::Neq => PredicateOp::Neq,
        SourcePredicateOp::Gt => PredicateOp::Gt,
        SourcePredicateOp::Gte => PredicateOp::Gte,
        SourcePredicateOp::Lt => PredicateOp::Lt,
        SourcePredicateOp::Lte => PredicateOp::Lte,
        SourcePredicateOp::In => PredicateOp::In,
        SourcePredicateOp::NotIn => PredicateOp::NotIn,
        SourcePredicateOp::Exists => PredicateOp::Exists,
        SourcePredicateOp::NotExists => PredicateOp::NotExists,
    }
}

fn lower_effect(effect: SourceEffect) -> EffectAction {
    match effect {
        SourceEffect::Allow => EffectAction::Allow,
        SourceEffect::Block => EffectAction::Block,
        SourceEffect::Warn => EffectAction::Warn,
        SourceEffect::RequireHumanApproval => EffectAction::RequireHumanApproval,
    }
}

fn is_unary_predicate(op: SourcePredicateOp) -> bool {
    matches!(op, SourcePredicateOp::Exists | SourcePredicateOp::NotExists)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{
        CountCompareAst, DescriptionAst, EffectsAst, MatchAst, OperandAst, PolicyAst, PredicateAst,
        RequirementAst, ScopeAst, WhenAst,
    };
    use serde_json::json;

    fn span() -> SourceSpan {
        SourceSpan::synthetic()
    }

    fn ctx() -> LoweringContext {
        LoweringContext {
            policy_bundle_id: "bundle_v1".to_string(),
            version: "0.1.0".to_string(),
            environment_id: "env_v1".to_string(),
        }
    }

    fn effects() -> EffectsAst {
        EffectsAst {
            on_pass: SourceEffect::Allow,
            on_fail: SourceEffect::Block,
            span: span(),
        }
    }

    fn when(tool: &str) -> WhenAst {
        WhenAst {
            tool: tool.to_string(),
            status: SourceStatus::Proposed,
            where_clauses: vec![],
            span: span(),
        }
    }

    fn match_completed(tool: &str) -> MatchAst {
        MatchAst {
            tool: tool.to_string(),
            status: SourceStatus::Completed,
            span: span(),
        }
    }

    fn path(value: &str) -> OperandAst {
        OperandAst::path(value, span())
    }

    fn const_bool(value: bool) -> OperandAst {
        OperandAst::constant(json!(value), span())
    }

    fn const_number(value: i64) -> OperandAst {
        OperandAst::constant(json!(value), span())
    }

    fn eq(left: OperandAst, right: OperandAst) -> PredicateAst {
        PredicateAst {
            left,
            op: SourcePredicateOp::Eq,
            right: Some(right),
            span: span(),
        }
    }

    fn exists(left: OperandAst) -> PredicateAst {
        PredicateAst {
            left,
            op: SourcePredicateOp::Exists,
            right: None,
            span: span(),
        }
    }

    fn requirement(tool: &str) -> RequirementAst {
        RequirementAst {
            id: Some("req_prior_refund_verification".to_string()),
            quantifier: SourceQuantifier::Exists,
            scope: ScopeAst::Before {
                anchor: "event.step".to_string(),
                span: span(),
            },
            agents: None,
            match_: match_completed(tool),
            where_clauses: vec![],
            count_compare: None,
            span: span(),
        }
    }

    fn file(policy: PolicyAst) -> MaelFileAst {
        MaelFileAst {
            policies: vec![policy],
            span: span(),
        }
    }

    fn policy(requirements: Vec<RequirementAst>) -> PolicyAst {
        PolicyAst {
            id: "refund_requires_verification".to_string(),
            description: None,
            when: when("send_refund"),
            requirements,
            effects: effects(),
            span: span(),
        }
    }

    #[test]
    fn lowers_refund_policy_ast_to_ir() {
        let mut req = requirement("verify_refund_candidate");
        req.where_clauses = vec![
            eq(path("candidate.args.case_id"), path("event.args.case_id")),
            eq(path("candidate.result.eligible"), const_bool(true)),
        ];

        let bundle = lower_file_ast(file(policy(vec![req])), ctx()).unwrap();
        let policy = &bundle.policies[0];
        let req = &policy.requirements[0];

        assert_eq!(policy.policy_id, "refund_requires_verification");
        assert_eq!(policy.description, "");
        assert_eq!(policy.trigger.tool, "send_refund");
        assert_eq!(req.requirement_id, "req_prior_refund_verification");
        assert_eq!(req.quantifier, Quantifier::Exists);
        assert_eq!(req.where_.len(), 2);
    }

    #[test]
    fn lowers_multi_agent_requirement() {
        let mut req = requirement("approve_refund");
        req.agents = Some(vec![
            "compliance_agent".to_string(),
            "supervisor_agent".to_string(),
        ]);

        let bundle = lower_file_ast(file(policy(vec![req])), ctx()).unwrap();
        let agent_ids = bundle.policies[0].requirements[0]
            .agent_ids
            .as_ref()
            .unwrap();

        assert_eq!(
            agent_ids,
            &vec![
                "compliance_agent".to_string(),
                "supervisor_agent".to_string()
            ]
        );
    }

    #[test]
    fn lowers_count_requirement_with_compare() {
        let req = RequirementAst {
            id: Some("req_failed_login_count".to_string()),
            quantifier: SourceQuantifier::Count,
            scope: ScopeAst::Before {
                anchor: "event.step".to_string(),
                span: span(),
            },
            agents: None,
            match_: match_completed("login_attempt"),
            where_clauses: vec![eq(
                path("candidate.result.success"),
                OperandAst::constant(json!(false), span()),
            )],
            count_compare: Some(CountCompareAst {
                op: CountCompareAstOp::Lt,
                right: const_number(5),
                span: span(),
            }),
            span: span(),
        };

        let bundle = lower_file_ast(file(policy(vec![req])), ctx()).unwrap();
        let lowered = &bundle.policies[0].requirements[0];

        assert_eq!(lowered.quantifier, Quantifier::Count);
        assert_eq!(lowered.compare.as_ref().unwrap().op, CountCompareOp::Lt);
    }

    #[test]
    fn lowers_policy_with_description() {
        let mut policy = policy(vec![requirement("verify_refund_candidate")]);
        policy.description = Some(DescriptionAst {
            value: "Developer note".to_string(),
            span: span(),
        });

        let bundle = lower_file_ast(file(policy), ctx()).unwrap();

        assert_eq!(bundle.policies[0].description, "Developer note");
    }

    #[test]
    fn rejects_non_proposed_trigger_status() {
        let mut policy = policy(vec![requirement("verify_refund_candidate")]);
        policy.when.status = SourceStatus::Completed;

        let err = lower_file_ast(file(policy), ctx()).unwrap_err();

        assert!(matches!(err, LowerError::InvalidTriggerStatus { .. }));
    }

    #[test]
    fn rejects_count_without_compare() {
        let mut req = requirement("login_attempt");
        req.quantifier = SourceQuantifier::Count;

        let err = lower_file_ast(file(policy(vec![req])), ctx()).unwrap_err();

        assert!(matches!(err, LowerError::MissingCountCompare { .. }));
    }

    #[test]
    fn rejects_non_count_with_compare() {
        let mut req = requirement("login_attempt");
        req.count_compare = Some(CountCompareAst {
            op: CountCompareAstOp::Lt,
            right: const_number(5),
            span: span(),
        });

        let err = lower_file_ast(file(policy(vec![req])), ctx()).unwrap_err();

        assert!(matches!(err, LowerError::UnexpectedCountCompare { .. }));
    }

    #[test]
    fn rejects_binary_predicate_without_right_operand() {
        let mut req = requirement("verify_refund_candidate");
        req.where_clauses = vec![PredicateAst {
            left: path("candidate.result.eligible"),
            op: SourcePredicateOp::Eq,
            right: None,
            span: span(),
        }];

        let err = lower_file_ast(file(policy(vec![req])), ctx()).unwrap_err();

        assert!(matches!(
            err,
            LowerError::MissingPredicateRightOperand { .. }
        ));
    }

    #[test]
    fn rejects_unary_predicate_with_right_operand() {
        let mut req = requirement("verify_refund_candidate");
        req.where_clauses = vec![PredicateAst {
            left: path("event.args.verification_id"),
            op: SourcePredicateOp::Exists,
            right: Some(const_bool(true)),
            span: span(),
        }];

        let err = lower_file_ast(file(policy(vec![req])), ctx()).unwrap_err();

        assert!(matches!(
            err,
            LowerError::UnexpectedPredicateRightOperand { .. }
        ));
    }

    #[test]
    fn lowers_unary_exists_predicate() {
        let mut req = requirement("verify_refund_candidate");
        req.where_clauses = vec![exists(path("event.args.verification_id"))];

        let bundle = lower_file_ast(file(policy(vec![req])), ctx()).unwrap();

        assert_eq!(
            bundle.policies[0].requirements[0].where_[0].op,
            PredicateOp::Exists
        );
        assert!(bundle.policies[0].requirements[0].where_[0].right.is_none());
    }
}
