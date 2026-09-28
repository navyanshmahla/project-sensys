mod common;

use common::{ctx, refund_source};
use mael_engine::{
    compile_mael_source, DecisionIr, MaelKernel, RuntimeContext, RustKernel, ToolCallIr,
    ToolCallMetadata, ToolCallStatus,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn rust_kernel_allows_refund_after_matching_verification() {
    let compiled = compile_mael_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new_with_context(
        &compiled,
        RuntimeContext {
            env: json!({ "min_risk_score": 50, "max_refund_amount": 1000, "region": "us" }),
        },
    )
    .unwrap();

    kernel.append_event(&verification_event()).unwrap();
    let decision = kernel.decide(&refund_event()).unwrap();

    assert_eq!(decision.decision, DecisionIr::Allow);
    assert_eq!(decision.policy_results.len(), 1);
    assert!(decision.policy_results[0].passed);
}

#[test]
fn rust_kernel_blocks_refund_without_matching_verification() {
    let compiled = compile_mael_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new_with_context(
        &compiled,
        RuntimeContext {
            env: json!({ "min_risk_score": 50, "max_refund_amount": 1000, "region": "us" }),
        },
    )
    .unwrap();

    let decision = kernel.decide(&refund_event()).unwrap();

    assert_eq!(decision.decision, DecisionIr::Block);
    assert_eq!(decision.policy_results.len(), 1);
    assert!(!decision.policy_results[0].passed);
}

#[test]
fn rust_kernel_uses_unmatched_tool_default_when_no_policy_triggers() {
    let source = r#"
        tool ping {
          args {}
          result {}
        }

        runtime {
          unmatched_tool: warn
          malformed_event: block
        }
    "#;
    let compiled = compile_mael_source(source, ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();

    let decision = kernel
        .decide(&ToolCallIr {
            tool_call_id: "call_ping".into(),
            step: 1,
            tool: "ping".into(),
            status: ToolCallStatus::Proposed,
            args: json!({}),
            result: None,
            error: None,
            metadata: metadata("agent_a", "2026-09-26T10:00:00Z"),
        })
        .unwrap();

    assert_eq!(decision.decision, DecisionIr::Warn);
    assert!(decision.policy_results.is_empty());
}

#[test]
fn rust_kernel_combines_policy_effects_by_severity() {
    let source = r#"
        tool send_refund {
          args { case_id: string }
          result {}
        }

        tool verify_refund {
          args { case_id: string }
          result { eligible: boolean }
        }

        policy warn_policy {
          when send_refund proposed
          require exists before event.step {
            match verify_refund completed
            where candidate.args.case_id == event.args.case_id
            where candidate.result.eligible == true
          }
          on pass allow
          on fail warn
        }

        policy human_policy {
          when send_refund proposed
          require exists before event.step {
            match verify_refund completed
            where candidate.args.case_id == event.args.case_id
            where candidate.result.eligible == true
          }
          on pass allow
          on fail require_human_approval
        }
    "#;
    let compiled = compile_mael_source(source, ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();

    let decision = kernel
        .decide(&ToolCallIr {
            tool_call_id: "call_refund".into(),
            step: 2,
            tool: "send_refund".into(),
            status: ToolCallStatus::Proposed,
            args: json!({ "case_id": "case_123" }),
            result: None,
            error: None,
            metadata: metadata("agent_a", "2026-09-26T10:01:00Z"),
        })
        .unwrap();

    assert_eq!(decision.decision, DecisionIr::RequireHumanApproval);
    assert_eq!(decision.policy_results.len(), 2);
}

#[test]
fn rust_kernel_rejects_appending_proposed_event() {
    let compiled = compile_mael_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();

    let err = kernel.append_event(&refund_event()).unwrap_err();

    assert!(err
        .to_string()
        .contains("proposed events cannot be appended"));
}

fn verification_event() -> ToolCallIr {
    ToolCallIr {
        tool_call_id: "call_verify".into(),
        step: 10,
        tool: "verify_refund_candidate".into(),
        status: ToolCallStatus::Completed,
        args: json!({
            "case_id": "case_123",
            "customer_id": "cust_77"
        }),
        result: Some(json!({
            "eligible": true,
            "verification_id": "verif_abc",
            "allowed_customer_ids": ["cust_77"],
            "tags": ["refund"],
            "profile": {
                "risk_score": 80,
                "tier": "standard"
            }
        })),
        error: None,
        metadata: metadata("support_agent", "2026-09-26T10:00:00Z"),
    }
}

fn refund_event() -> ToolCallIr {
    ToolCallIr {
        tool_call_id: "call_refund".into(),
        step: 12,
        tool: "send_refund".into(),
        status: ToolCallStatus::Proposed,
        args: json!({
            "case_id": "case_123",
            "customer_id": "cust_77",
            "amount": 750,
            "verification_id": "verif_abc",
            "payload": "manual_review"
        }),
        result: None,
        error: None,
        metadata: metadata("support_agent", "2026-09-26T10:01:00Z"),
    }
}

fn metadata(agent_id: &str, timestamp: &str) -> ToolCallMetadata {
    ToolCallMetadata {
        agent_id: agent_id.into(),
        run_id: "run_001".into(),
        timestamp: timestamp.into(),
        extra: BTreeMap::new(),
    }
}
