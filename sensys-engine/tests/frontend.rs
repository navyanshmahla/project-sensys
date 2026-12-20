use sensys_engine::policy_ir::{
    RelationSourceIr, SelectModeIr, TemporalScopeIr, TypeIr,
};
use sensys_engine::{
    compile_sensys_source, to_canonical_cbor, to_debug_json,
    CompileError, CompiledPolicyProgramIr, LoweringContext,
};
use proptest::prelude::*;
use std::{fs, process::Command};

fn ctx() -> LoweringContext {
    LoweringContext {
        policy_bundle_id: "refund".into(),
        version: "0.2.0".into(),
        environment_id: "support".into(),
    }
}

fn source() -> &'static str {
    r#"
SENSYS 1
TOOL get_payment {
  ARGS { payment_id: string }
  RESULT { amount: number currency: string }
}
TOOL send_refund {
  ARGS { payment_id: string customer_id: string amount: number currency: string }
  RESULT { refund_id: string }
}
ENV {
  daily_refund_limit: number
  refund_ratio: number = 50%
  supported_currencies: array<string>
}
AGENTS { support_agent compliance_agent }
RUNTIME {
  UNMATCHED_TOOL: BLOCK
  MALFORMED_EVENT: BLOCK
  MISSING_VALUE: REQUIRE_HUMAN_APPROVAL
  EVALUATION_ERROR: BLOCK
}
POLICY refund_limit {
  DESCRIPTION "Refunds are bounded by payment and daily total."
  WHEN send_refund.PROPOSED WHERE event.args.amount > 0
  LET payment =
    SELECT LATEST p
    FROM get_payment.COMPLETED AS p
    WHERE p.args.payment_id == event.args.payment_id
    BEFORE event.step
  LET stats =
    SELECT { total: SUM(r.args.amount) count: COUNT() }
    FROM send_refund.COMPLETED AS r
    WHERE r.args.customer_id == event.args.customer_id
    WITHIN 24h
  REQUIRE payment EXISTS
  REQUIRE event.args.currency == payment.result.currency
  REQUIRE event.args.currency IN env.supported_currencies
  REQUIRE event.args.amount <= payment.result.amount * env.refund_ratio
  REQUIRE stats.total + event.args.amount <= env.daily_refund_limit
  ON PASS ALLOW
  ON FAIL BLOCK
}
"#
}

#[test]
fn compiles_complete_contract() {
    let artifact = compile_sensys_source(source(), ctx()).unwrap();
    assert_eq!(artifact.ir_version, 1);
    assert_eq!(artifact.bundle.policies.len(), 1);
    assert_eq!(artifact.bundle.policies[0].bindings.len(), 2);
    assert_eq!(
        artifact.bundle.policies[0].bindings[0].query.select.mode,
        SelectModeIr::Latest
    );
    assert!(
        matches!(artifact.bundle.policies[0].bindings[1].query.temporal,Some(TemporalScopeIr::WithinDuration{ref nanoseconds}) if nanoseconds=="86400000000000")
    );
    assert_eq!(
        artifact.bundle.policies[0].effects.on_missing,
        sensys_engine::policy_ir::DecisionIr::RequireHumanApproval
    );
    let env = artifact.environment.unwrap();
    let ratio = env
        .fields
        .iter()
        .find(|f| f.name == "refund_ratio")
        .unwrap();
    let default = &serde_json::to_value(ratio).unwrap()["default"];
    assert_eq!(default["value"]["value"], serde_json::json!({"numerator": "1", "denominator": "2"}), "{default}");
}

#[test]
fn serializes_both_formats() {
    let artifact = compile_sensys_source(source(), ctx()).unwrap();
    let json = to_debug_json(&artifact).unwrap();
    assert!(String::from_utf8(json)
        .unwrap()
        .contains("\"ir_version\": 1"));
    let a = to_canonical_cbor(&artifact).unwrap();
    let b = to_canonical_cbor(&artifact).unwrap();
    assert_eq!(a, b);
    let decoded: CompiledPolicyProgramIr = cbor2::de::from_slice(&a).unwrap();
    assert_eq!(decoded, artifact);
}

#[test]
fn supports_join_group_and_relation_binding() {
    let src = r#"SENSYS 1
      TOOL verify { ARGS { case_id: string } RESULT { approved: boolean } }
      TOOL pay { ARGS { case_id: string amount: number } RESULT {} }
      POLICY p {
        WHEN pay.PROPOSED
        LET rows = SELECT ALL { case_id: v.args.case_id amount: a.args.amount }
          FROM verify.COMPLETED AS v
          JOIN pay.COMPLETED AS a ON a.args.case_id == v.args.case_id
          BEFORE event.step
        LET approved = SELECT ALL x FROM rows AS x WHERE x.amount > 0
        REQUIRE ALL(x IN approved, x.amount <= event.args.amount)
        ON PASS ALLOW ON FAIL BLOCK
      }"#;
    let artifact = compile_sensys_source(src, ctx()).unwrap();
    let second = &artifact.bundle.policies[0].bindings[1];
    assert!(matches!(
        second.query.from.source,
        RelationSourceIr::Binding { .. }
    ));
    assert!(matches!(second.result_type, TypeIr::Array { .. }));
}

#[test]
fn rejects_proposed_history_and_forward_bindings() {
    let proposed = source().replace("get_payment.COMPLETED", "get_payment.PROPOSED");
    assert!(compile_sensys_source(&proposed, ctx())
        .unwrap_err()
        .to_string()
        .contains("cannot read PROPOSED"));
    let forward = source().replace("FROM get_payment.COMPLETED AS p", "FROM later AS p");
    assert!(compile_sensys_source(&forward, ctx())
        .unwrap_err()
        .to_string()
        .contains("unknown or forward binding"));
}

#[test]
fn rejects_binding_only_temporal_scope_and_type_errors() {
    let src = r#"SENSYS 1
      TOOL pay { ARGS { amount: number } RESULT {} }
      POLICY p {
        WHEN pay.PROPOSED
        LET rows = SELECT ALL p FROM pay.COMPLETED AS p
        LET recent = SELECT ALL x FROM rows AS x WITHIN 2 STEPS
        REQUIRE event.args.amount == "wrong"
        ON PASS ALLOW ON FAIL BLOCK
      }"#;
    let err = compile_sensys_source(src, ctx()).unwrap_err().to_string();
    assert!(err.contains("temporal scope requires"));
}

#[test]
fn supports_grouping_and_temporal_algebra() {
    let src = r#"SENSYS 1
      TOOL refund { ARGS { customer_id: string amount: number } RESULT {} }
      POLICY p {
        WHEN refund.PROPOSED
        LET totals = SELECT ALL { customer: r.args.customer_id total: SUM(r.args.amount) }
          FROM refund.COMPLETED AS r
          WITHIN 24h
          GROUP BY r.args.customer_id
          HAVING SUM(r.args.amount) > 0
          ORDER BY SUM(r.args.amount) DESC
        LET last = SELECT LATEST r FROM refund.COMPLETED AS r BEFORE event.step
        REQUIRE ALL(x IN totals, x.total <= event.args.amount)
        REQUIRE last NOT EXISTS OR event.metadata.timestamp - last.metadata.timestamp >= 15m
        ON PASS ALLOW ON FAIL BLOCK ON MISSING WARN ON ERROR BLOCK
      }"#;
    let artifact = compile_sensys_source(src, ctx()).unwrap();
    assert_eq!(
        artifact.bundle.policies[0].bindings[0].query.group_by.len(),
        1
    );
}

#[test]
fn cli_compiles_json() {
    let unique = format!("sensys_{}_contract", std::process::id());
    let input = std::env::temp_dir().join(format!("{unique}.sensys"));
    let output = std::env::temp_dir().join(format!("{unique}.json"));
    fs::write(&input, source()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_sensys"))
        .arg("compile")
        .arg(&input)
        .arg("--out")
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let json = fs::read_to_string(&output).unwrap();
    assert!(json.contains("\"format\": \"sensys.core.v1\""), "{json}");
    assert!(json.contains("\"version\": 1"), "{json}");
    let _ = fs::remove_file(input);
    let _ = fs::remove_file(output);
}

#[test]
fn rejects_unknown_explicit_language_version() {
    let CompileError::Parse(err) = compile_sensys_source("SENSYS 3", ctx()).unwrap_err() else {
        panic!("expected a parse error")
    };
    assert!(err.message.contains("unsupported"));
}

#[test]
fn restricts_before_anchor_and_preserves_per_source_scopes() {
    let invalid = source().replace("BEFORE event.step", "BEFORE p.step");
    let err = compile_sensys_source(&invalid, ctx())
        .unwrap_err()
        .to_string();
    assert!(err.contains("exactly `event.step`"));

    let scoped = r#"SENSYS 1
      TOOL verify { ARGS { case_id: string } RESULT {} }
      TOOL approve { ARGS { case_id: string } RESULT {} }
      TOOL pay { ARGS { case_id: string } RESULT {} }
      POLICY p {
        WHEN pay.PROPOSED
        LET matches = SELECT ALL { v: v a: a }
          FROM verify.COMPLETED AS v WITHIN 30d
          JOIN approve.COMPLETED AS a WITHIN 24h ON a.args.case_id == v.args.case_id
        REQUIRE matches EXISTS
        ON PASS ALLOW ON FAIL BLOCK
      }"#;
    let artifact = compile_sensys_source(scoped, ctx()).unwrap();
    let query = &artifact.bundle.policies[0].bindings[0].query;
    assert!(query.from.temporal.is_some());
    assert!(query.joins[0].relation.temporal.is_some());
    assert!(query.temporal.is_none());
}

#[test]
fn allows_null_equality_but_rejects_visible_name_shadowing() {
    let nullable = r#"SENSYS 1
      TOOL inspect { ARGS { note: string? count: number } RESULT {} }
      POLICY p {
        WHEN inspect.PROPOSED
        REQUIRE event.args.note == NULL
        REQUIRE event.args.count >= 0
        ON PASS ALLOW ON FAIL BLOCK
      }"#;
    compile_sensys_source(nullable, ctx()).unwrap();

    let shadowing = r#"SENSYS 1
      TOOL inspect { ARGS {} RESULT {} }
      POLICY p {
        WHEN inspect.PROPOSED
        LET payment = SELECT ALL x FROM inspect.COMPLETED AS x
        LET check = SELECT ALL payment FROM inspect.COMPLETED AS payment
        REQUIRE check EXISTS
        ON PASS ALLOW ON FAIL BLOCK
      }"#;
    let err = compile_sensys_source(shadowing, ctx())
        .unwrap_err()
        .to_string();
    assert!(err.contains("conflicts with visible binding"));
}

#[test]
fn requires_uppercase_keywords_but_allows_lowercase_keyword_like_fields() {
    let lowercase = source().replace("POLICY refund_limit", "policy refund_limit");
    assert!(compile_sensys_source(&lowercase, ctx()).is_err());

    let CompileError::Parse(lowercase_header) = compile_sensys_source("sensys 1", ctx()).unwrap_err() else {
        panic!("expected a parse error")
    };
    assert!(lowercase_header.message.contains("uppercase"));

    let valid = r#"SENSYS 1
      TOOL inspect { ARGS { count: number all: boolean } RESULT {} }
      POLICY p {
        WHEN inspect.PROPOSED
        REQUIRE event.args.count > 0 AND event.args.all == TRUE
        ON PASS ALLOW ON FAIL BLOCK
      }"#;
    compile_sensys_source(valid, ctx()).unwrap();
}

proptest! {
    #[test]
    fn arbitrary_source_never_panics(body in ".{0,300}") {
        let source=format!("SENSYS 1\n{body}");
        let result=std::panic::catch_unwind(||compile_sensys_source(&source,ctx()));
        prop_assert!(result.is_ok());
    }
}

#[test]
fn runtime_max_lateness_is_optional_and_lowers_to_nanoseconds() {
    let without = compile_sensys_source(source(), ctx()).unwrap();
    assert_eq!(without.runtime.max_lateness, None);
    assert!(!to_canonical_cbor(&without)
        .unwrap()
        .windows(12)
        .any(|w| w == b"max_lateness"));
    let with = source().replace(
        "EVALUATION_ERROR: BLOCK",
        "EVALUATION_ERROR: BLOCK\n  MAX_LATENESS: 30s",
    );
    let artifact = compile_sensys_source(&with, ctx()).unwrap();
    assert_eq!(
        artifact.runtime.max_lateness.as_deref(),
        Some("30000000000")
    );
    let duplicate = with.replace("MAX_LATENESS: 30s", "MAX_LATENESS: 30s\n  MAX_LATENESS: 1m");
    assert!(compile_sensys_source(&duplicate, ctx())
        .unwrap_err()
        .to_string()
        .contains("duplicate runtime key"));
    let bad = with.replace("MAX_LATENESS: 30s", "MAX_LATENESS: BLOCK");
    assert!(compile_sensys_source(&bad, ctx()).is_err());
}

#[test]
fn decimal_durations_lower_exactly_and_are_never_dropped() {
    let lateness = |d: &str| {
        source().replace(
            "EVALUATION_ERROR: BLOCK",
            &format!("EVALUATION_ERROR: BLOCK\n  MAX_LATENESS: {d}"),
        )
    };
    let artifact = compile_sensys_source(&lateness("1.5s"), ctx()).unwrap();
    assert_eq!(artifact.runtime.max_lateness.as_deref(), Some("1500000000"));
    let artifact = compile_sensys_source(&lateness("0.25ms"), ctx()).unwrap();
    assert_eq!(artifact.runtime.max_lateness.as_deref(), Some("250000"));
    for bad in ["1.5ns", "0.0001us"] {
        assert!(compile_sensys_source(&lateness(bad), ctx())
            .unwrap_err()
            .to_string()
            .contains("not a whole number of nanoseconds"));
    }

    let window = source().replace("WITHIN 24h", "WITHIN 1.5h");
    let artifact = compile_sensys_source(&window, ctx()).unwrap();
    assert!(matches!(
        artifact.bundle.policies[0].bindings[1].query.temporal,
        Some(TemporalScopeIr::WithinDuration { ref nanoseconds }) if nanoseconds == "5400000000000"
    ));
    let window = source().replace("WITHIN 24h", "WITHIN 0.5ns");
    assert!(compile_sensys_source(&window, ctx()).is_err());
}
