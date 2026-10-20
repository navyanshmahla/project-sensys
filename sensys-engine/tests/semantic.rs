mod common;

use common::{ctx, refund_source};
use sensys_engine::{compile_sensys_source, CompileError, SemanticError, SourcePredicateOp};

#[test]
fn accepts_nested_objects_arrays_metadata_and_any_equality() {
    compile_sensys_source(refund_source(), ctx()).unwrap();
}

#[test]
fn rejects_missing_nested_object_field() {
    let err = compile_err(&refund_source().replace(
        "candidate.result.profile.risk_score",
        "candidate.result.profile.missing_score",
    ));

    assert!(
        matches!(err, CompileError::Semantic(SemanticError::UnknownPathField { segment, .. }) if segment == "missing_score")
    );
}

#[test]
fn rejects_field_access_through_array() {
    let err = compile_err(&refund_source().replace(
        "candidate.metadata.agent_id == \"support_agent\"",
        "candidate.result.tags.label == \"vip\"",
    ));

    assert!(
        matches!(err, CompileError::Semantic(SemanticError::InvalidPath { path, .. }) if path == "candidate.result.tags.label")
    );
}

#[test]
fn rejects_in_operator_with_incompatible_array_items() {
    let err = compile_err(&refund_source().replace(
        "event.args.customer_id in candidate.result.allowed_customer_ids",
        "event.args.amount in candidate.result.allowed_customer_ids",
    ));

    assert!(matches!(
        err,
        CompileError::Semantic(SemanticError::InvalidOperatorForTypes {
            op: SourcePredicateOp::In,
            ..
        })
    ));
}

#[test]
fn rejects_ordering_against_string_env_field() {
    let err = compile_err(&refund_source().replace(
        "candidate.result.profile.risk_score >= env.min_risk_score",
        "candidate.result.profile.risk_score >= env.region",
    ));

    assert!(matches!(
        err,
        CompileError::Semantic(SemanticError::InvalidOperatorForTypes {
            op: SourcePredicateOp::Gte,
            ..
        })
    ));
}

#[test]
fn rejects_duplicate_top_level_env_block() {
    let err = compile_err(&refund_source().replace(
        "agents {\n      support_agent",
        "env { another_limit: number }\n\n    agents {\n      support_agent",
    ));

    assert!(
        matches!(err, CompileError::Parse(parse_err) if parse_err.message.contains("duplicate `env`"))
    );
}

#[test]
fn rejects_duplicate_top_level_agents_block() {
    let err = compile_err(&refund_source().replace(
        "runtime {\n      unmatched_tool",
        "agents { supervisor_agent }\n\n    runtime {\n      unmatched_tool",
    ));

    assert!(
        matches!(err, CompileError::Parse(parse_err) if parse_err.message.contains("duplicate `agents`"))
    );
}

#[test]
fn rejects_duplicate_top_level_runtime_block() {
    let err = compile_err(&refund_source().replace(
        "policy refund_requires_verification",
        "runtime { unmatched_tool: block malformed_event: block }\n\n    policy refund_requires_verification",
    ));

    assert!(
        matches!(err, CompileError::Parse(parse_err) if parse_err.message.contains("duplicate `runtime`"))
    );
}

fn compile_err(source: &str) -> CompileError {
    compile_sensys_source(source, ctx()).unwrap_err()
}
