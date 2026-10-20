#![allow(dead_code)]

use sensys_engine::LoweringContext;
use std::path::PathBuf;

#[cfg(test)]
use sensys_engine::{
    AgentsDeclAst, EffectsAst, EnvDeclAst, FieldDeclAst, SenSysFileAst, MatchAst, OperandAst,
    PolicyAst, PredicateAst, RequirementAst, ScopeAst, SourceEffect, SourcePredicateOp,
    SourceQuantifier, SourceSpan, SourceStatus, ToolDeclAst, TypeAst, WhenAst,
};
#[cfg(test)]
use proptest::prelude::*;
#[cfg(test)]
use serde_json::json;

pub fn ctx() -> LoweringContext {
    LoweringContext {
        policy_bundle_id: "refund_policy_bundle_v1".to_string(),
        version: "0.1.0".to_string(),
        environment_id: "customer_support_refunds_v1".to_string(),
    }
}

pub fn refund_source() -> &'static str {
    r#"
    tool send_refund {
      args {
        case_id: string
        customer_id: string
        amount: number
        verification_id: string?
        payload: any
      }

      result {
        refund_id: string
        status: string
      }
    }

    tool verify_refund_candidate {
      args {
        case_id: string
        customer_id: string
      }

      result {
        eligible: boolean
        verification_id: string
        allowed_customer_ids: array<string>
        tags: array<string>
        profile: object {
          risk_score: number
          tier: string
        }
      }
    }

    env {
      max_refund_amount: number
      min_risk_score: number
      region: string
    }

    agents {
      support_agent
      compliance_agent
    }

    runtime {
      unmatched_tool: block
      malformed_event: block
    }

    policy refund_requires_verification {
      description "Refunds require eligibility verification for the same case and customer."

      when send_refund proposed

      require exists before event.step {
        agents ["support_agent", "compliance_agent"]
        match verify_refund_candidate completed
        where candidate.args.case_id == event.args.case_id
        where event.args.customer_id in candidate.result.allowed_customer_ids
        where candidate.result.eligible == true
        where candidate.result.verification_id == event.args.verification_id
        where candidate.result.profile.risk_score >= env.min_risk_score
        where candidate.metadata.agent_id == "support_agent"
        where event.args.payload == "manual_review"
      }

      on pass allow
      on fail block
    }
    "#
}

pub fn unique_temp_path(name: &str) -> PathBuf {
    let unique = format!(
        "sensys_engine_test_{}_{}_{}",
        name,
        std::process::id(),
        std::thread::current().name().unwrap_or("thread")
    );
    std::env::temp_dir().join(unique)
}

#[cfg(test)]
pub fn span() -> SourceSpan {
    SourceSpan::synthetic()
}

#[cfg(test)]
pub fn ident_strategy() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{0,12}".prop_map(|value| value)
}

#[cfg(test)]
pub fn primitive_type_strategy() -> impl Strategy<Value = TypeAst> {
    prop_oneof![
        Just(TypeAst::String { span: span() }),
        Just(TypeAst::Number { span: span() }),
        Just(TypeAst::Boolean { span: span() }),
        Just(TypeAst::Null { span: span() }),
        Just(TypeAst::Any { span: span() }),
    ]
}

#[cfg(test)]
pub fn field_strategy() -> impl Strategy<Value = FieldDeclAst> {
    (ident_strategy(), primitive_type_strategy(), any::<bool>()).prop_map(|(name, ty, optional)| {
        FieldDeclAst {
            name,
            ty,
            optional,
            span: span(),
        }
    })
}

#[cfg(test)]
pub fn unique_fields_strategy() -> impl Strategy<Value = Vec<FieldDeclAst>> {
    prop::collection::btree_map(
        ident_strategy(),
        (primitive_type_strategy(), any::<bool>()),
        0..5,
    )
    .prop_map(|fields| {
        fields
            .into_iter()
            .map(|(name, (ty, optional))| FieldDeclAst {
                name,
                ty,
                optional,
                span: span(),
            })
            .collect()
    })
}

#[cfg(test)]
pub fn simple_valid_ast_strategy() -> impl Strategy<Value = SenSysFileAst> {
    (
        ident_strategy(),
        ident_strategy(),
        ident_strategy(),
        ident_strategy(),
        any::<bool>(),
    )
        .prop_map(
            |(trigger_tool, dependency_tool, policy_id, requirement_id, eligible)| {
                let trigger_tool = format!("trigger_{trigger_tool}");
                let dependency_tool = format!("dependency_{dependency_tool}");
                let policy_id = format!("policy_{policy_id}");
                let requirement_id = format!("req_{requirement_id}");

                SenSysFileAst {
                    tools: vec![
                        ToolDeclAst {
                            name: trigger_tool.clone(),
                            args: vec![FieldDeclAst {
                                name: "case_id".to_string(),
                                ty: TypeAst::String { span: span() },
                                optional: false,
                                span: span(),
                            }],
                            result: vec![],
                            span: span(),
                        },
                        ToolDeclAst {
                            name: dependency_tool.clone(),
                            args: vec![FieldDeclAst {
                                name: "case_id".to_string(),
                                ty: TypeAst::String { span: span() },
                                optional: false,
                                span: span(),
                            }],
                            result: vec![FieldDeclAst {
                                name: "eligible".to_string(),
                                ty: TypeAst::Boolean { span: span() },
                                optional: false,
                                span: span(),
                            }],
                            span: span(),
                        },
                    ],
                    env: Some(EnvDeclAst {
                        fields: vec![],
                        span: span(),
                    }),
                    agents: Some(AgentsDeclAst {
                        agent_ids: vec!["agent_a".to_string()],
                        span: span(),
                    }),
                    runtime: None,
                    policies: vec![PolicyAst {
                        id: policy_id,
                        description: None,
                        when: WhenAst {
                            tool: trigger_tool,
                            status: SourceStatus::Proposed,
                            where_clauses: vec![],
                            span: span(),
                        },
                        requirements: vec![RequirementAst {
                            id: Some(requirement_id),
                            quantifier: SourceQuantifier::Exists,
                            scope: ScopeAst::Before {
                                anchor: "event.step".to_string(),
                                span: span(),
                            },
                            agents: Some(vec!["agent_a".to_string()]),
                            match_: MatchAst {
                                tool: dependency_tool,
                                status: SourceStatus::Completed,
                                span: span(),
                            },
                            where_clauses: vec![PredicateAst {
                                left: OperandAst::path("candidate.result.eligible", span()),
                                op: SourcePredicateOp::Eq,
                                right: Some(OperandAst::constant(json!(eligible), span())),
                                span: span(),
                            }],
                            count_compare: None,
                            span: span(),
                        }],
                        effects: EffectsAst {
                            on_pass: SourceEffect::Allow,
                            on_fail: SourceEffect::Block,
                            span: span(),
                        },
                        span: span(),
                    }],
                    span: span(),
                }
            },
        )
}

#[cfg(test)]
pub fn simple_valid_source(tool_suffix: &str, description: &str) -> String {
    format!(
        r#"
        tool send_{tool_suffix} {{
          args {{ case_id: string }}
          result {{ refund_id: string }}
        }}

        tool verify_{tool_suffix} {{
          args {{ case_id: string }}
          result {{ eligible: boolean }}
        }}

        agents {{ agent_a }}

        policy policy_{tool_suffix} {{
          description "{description}"
          when send_{tool_suffix} proposed
          require exists before event.step {{
            agents ["agent_a"]
            match verify_{tool_suffix} completed
            where candidate.args.case_id == event.args.case_id
            where candidate.result.eligible == true
          }}
          on pass allow
          on fail block
        }}
        "#
    )
}
