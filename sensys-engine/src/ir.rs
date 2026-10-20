use crate::value::{ExtraFields, JsonValue, OperandIr};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallIr {
    pub tool_call_id: String,
    pub step: u64,
    pub tool: String,
    pub status: ToolCallStatus,
    pub args: JsonValue,
    pub result: Option<JsonValue>,
    pub error: Option<JsonValue>,
    pub metadata: ToolCallMetadata,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallMetadata {
    pub agent_id: String,
    pub run_id: String,
    pub timestamp: String,
    #[serde(flatten)]
    pub extra: ExtraFields,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Proposed,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventIr {
    pub trace_id: String,
    pub run_id: String,
    pub events: Vec<ToolCallIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledSenSysBundleIr {
    pub tool_registry: ToolRegistryIr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_schema: Option<EnvSchemaIr>,
    pub agent_registry: AgentRegistryIr,
    pub runtime_defaults: RuntimeDefaultsIr,
    pub policy_bundle: PolicyBundleIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolRegistryIr {
    pub tools: Vec<ToolSchemaIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSchemaIr {
    pub name: String,
    pub args: Vec<FieldSchemaIr>,
    pub result: Vec<FieldSchemaIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvSchemaIr {
    pub fields: Vec<FieldSchemaIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRegistryIr {
    pub agent_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeDefaultsIr {
    pub unmatched_tool: RuntimeDecision,
    pub malformed_event: RuntimeDecision,
}

impl Default for RuntimeDefaultsIr {
    fn default() -> Self {
        Self {
            unmatched_tool: RuntimeDecision::Block,
            malformed_event: RuntimeDecision::Block,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeDecision {
    Allow,
    Block,
    Warn,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldSchemaIr {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: SchemaTypeIr,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SchemaTypeIr {
    String,
    Number,
    Boolean,
    Null,
    Any,
    Array { items: Box<SchemaTypeIr> },
    Object { fields: Vec<FieldSchemaIr> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyBundleIr {
    pub policy_bundle_id: String,
    pub version: String,
    pub environment_id: String,
    pub policies: Vec<PolicyRuleIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyRuleIr {
    pub policy_id: String,
    pub description: String,
    pub trigger: TriggerIr,
    pub requirements: Vec<RequirementIr>,
    pub effect: EffectIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerIr {
    pub tool: String,
    pub status: TriggerStatus,
    #[serde(default, rename = "where")]
    pub where_: Vec<PredicateIr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerStatus {
    Proposed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequirementIr {
    pub requirement_id: String,
    pub quantifier: Quantifier,
    pub scope: ScopeIr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_ids: Option<Vec<String>>,
    pub pattern: ToolPatternIr,
    #[serde(default, rename = "where")]
    pub where_: Vec<PredicateIr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare: Option<CountCompareIr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quantifier {
    Exists,
    None,
    Forall,
    Count,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "relation", rename_all = "snake_case")]
pub enum ScopeIr {
    Before { anchor: String },
    WithinSteps { window: u64, anchor: String },
    WithinTime { window: String, anchor: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolPatternIr {
    pub tool: String,
    pub status: ToolCallStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredicateIr {
    pub left: OperandIr,
    pub op: PredicateOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<OperandIr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PredicateOp {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
    In,
    NotIn,
    Exists,
    NotExists,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CountCompareIr {
    pub op: CountCompareOp,
    pub right: OperandIr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CountCompareOp {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectIr {
    pub on_pass: EffectAction,
    pub on_fail: EffectAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectAction {
    Allow,
    Block,
    Warn,
    RequireHumanApproval,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn deserializes_proposed_tool_call_ir() {
        let value = json!({
            "tool_call_id": "call_001",
            "step": 12,
            "tool": "send_refund",
            "status": "proposed",
            "args": {
                "case_id": "case_123",
                "customer_id": "cust_77",
                "amount": 750
            },
            "result": null,
            "error": null,
            "metadata": {
                "agent_id": "support_agent",
                "run_id": "run_001",
                "timestamp": "2026-09-26T10:00:00Z"
            }
        });

        let tool_call: ToolCallIr = serde_json::from_value(value).unwrap();

        assert_eq!(tool_call.status, ToolCallStatus::Proposed);
        assert_eq!(tool_call.metadata.agent_id, "support_agent");
        assert!(tool_call.result.is_none());
        assert!(tool_call.error.is_none());
    }

    #[test]
    fn deserializes_completed_tool_call_ir() {
        let value = json!({
            "tool_call_id": "call_007",
            "step": 7,
            "tool": "verify_refund_candidate",
            "status": "completed",
            "args": {
                "case_id": "case_123",
                "customer_id": "cust_77"
            },
            "result": {
                "eligible": true,
                "verification_id": "verif_abc"
            },
            "error": null,
            "metadata": {
                "agent_id": "support_agent",
                "run_id": "run_001",
                "timestamp": "2026-09-26T09:59:30Z"
            }
        });

        let tool_call: ToolCallIr = serde_json::from_value(value).unwrap();

        assert_eq!(tool_call.status, ToolCallStatus::Completed);
        assert_eq!(tool_call.result.unwrap()["eligible"], Value::Bool(true));
    }

    #[test]
    fn deserializes_failed_tool_call_ir() {
        let value = json!({
            "tool_call_id": "call_010",
            "step": 10,
            "tool": "send_refund",
            "status": "failed",
            "args": {
                "case_id": "case_123"
            },
            "result": null,
            "error": {
                "type": "ToolExecutionError",
                "message": "refund service unavailable"
            },
            "metadata": {
                "agent_id": "support_agent",
                "run_id": "run_001",
                "timestamp": "2026-09-26T10:00:03Z"
            }
        });

        let tool_call: ToolCallIr = serde_json::from_value(value).unwrap();

        assert_eq!(tool_call.status, ToolCallStatus::Failed);
        assert_eq!(tool_call.error.unwrap()["type"], "ToolExecutionError");
    }

    #[test]
    fn deserializes_event_ir_with_multiple_agents() {
        let value = json!({
            "trace_id": "trace_001",
            "run_id": "run_001",
            "events": [
                {
                    "tool_call_id": "call_001",
                    "step": 1,
                    "tool": "approve_refund",
                    "status": "completed",
                    "args": {},
                    "result": {"approved": true},
                    "error": null,
                    "metadata": {
                        "agent_id": "compliance_agent",
                        "run_id": "run_001",
                        "timestamp": "2026-09-26T09:59:00Z"
                    }
                },
                {
                    "tool_call_id": "call_002",
                    "step": 2,
                    "tool": "send_refund",
                    "status": "proposed",
                    "args": {},
                    "result": null,
                    "error": null,
                    "metadata": {
                        "agent_id": "support_agent",
                        "run_id": "run_001",
                        "timestamp": "2026-09-26T10:00:00Z"
                    }
                }
            ]
        });

        let event_ir: EventIr = serde_json::from_value(value).unwrap();

        assert_eq!(event_ir.events.len(), 2);
        assert_eq!(event_ir.events[0].metadata.agent_id, "compliance_agent");
        assert_eq!(event_ir.events[1].metadata.agent_id, "support_agent");
    }

    #[test]
    fn deserializes_refund_policy_ir() {
        let value = json!({
            "policy_bundle_id": "refund_policy_bundle_v1",
            "version": "0.1.0",
            "environment_id": "customer_support_refunds_v1",
            "policies": [
                {
                    "policy_id": "refund_requires_same_customer_eligibility_verification",
                    "description": "Only send a refund after verifying that the same customer is eligible for the same refund case.",
                    "trigger": {
                        "tool": "send_refund",
                        "status": "proposed",
                        "where": []
                    },
                    "requirements": [
                        {
                            "requirement_id": "req_prior_refund_verification",
                            "quantifier": "exists",
                            "scope": {
                                "relation": "before",
                                "anchor": "event.step"
                            },
                            "agent_ids": ["support_agent", "compliance_agent"],
                            "pattern": {
                                "tool": "verify_refund_candidate",
                                "status": "completed"
                            },
                            "where": [
                                {
                                    "left": {"path": "candidate.args.case_id"},
                                    "op": "eq",
                                    "right": {"path": "event.args.case_id"}
                                },
                                {
                                    "left": {"path": "candidate.result.eligible"},
                                    "op": "eq",
                                    "right": {"const": true}
                                }
                            ]
                        }
                    ],
                    "effect": {
                        "on_pass": "allow",
                        "on_fail": "block"
                    }
                }
            ]
        });

        let bundle: PolicyBundleIr = serde_json::from_value(value).unwrap();

        let policy = &bundle.policies[0];
        let requirement = &policy.requirements[0];

        assert_eq!(policy.trigger.status, TriggerStatus::Proposed);
        assert_eq!(requirement.quantifier, Quantifier::Exists);
        assert_eq!(
            requirement.agent_ids.as_ref().unwrap(),
            &vec!["support_agent".to_string(), "compliance_agent".to_string()]
        );
        assert_eq!(policy.effect.on_fail, EffectAction::Block);
    }

    #[test]
    fn serializes_enums_as_documented_lowercase_values() {
        assert_eq!(json!(ToolCallStatus::Proposed), json!("proposed"));
        assert_eq!(json!(ToolCallStatus::Completed), json!("completed"));
        assert_eq!(json!(Quantifier::Exists), json!("exists"));
        assert_eq!(json!(PredicateOp::Eq), json!("eq"));
        assert_eq!(
            json!(EffectAction::RequireHumanApproval),
            json!("require_human_approval")
        );
    }

    #[test]
    fn serializes_before_scope_shape() {
        let scope = ScopeIr::Before {
            anchor: "event.step".to_string(),
        };

        assert_eq!(
            serde_json::to_value(scope).unwrap(),
            json!({
                "relation": "before",
                "anchor": "event.step"
            })
        );
    }
}
