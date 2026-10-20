mod common;

use common::{ctx, simple_valid_source};
use sensys_engine::{compile_sensys_source, sha256_hex, to_canonical_cbor};

#[test]
fn adding_unused_tool_does_not_change_policy_bundle_logic() {
    let source = simple_valid_source("refund", "base");
    let with_unused_tool = format!(
        r#"
        tool unused_tool {{
          args {{ value: string }}
          result {{ ok: boolean }}
        }}
        {source}
        "#
    );

    let base = compile_sensys_source(&source, ctx()).unwrap();
    let changed = compile_sensys_source(&with_unused_tool, ctx()).unwrap();

    assert_eq!(base.policy_bundle, changed.policy_bundle);
    assert_ne!(
        base.tool_registry.tools.len(),
        changed.tool_registry.tools.len()
    );
}

#[test]
fn changing_description_only_changes_description_field() {
    let base = compile_sensys_source(&simple_valid_source("refund", "old note"), ctx()).unwrap();
    let changed = compile_sensys_source(&simple_valid_source("refund", "new note"), ctx()).unwrap();

    let mut base_policy = base.policy_bundle.policies[0].clone();
    let mut changed_policy = changed.policy_bundle.policies[0].clone();
    base_policy.description.clear();
    changed_policy.description.clear();

    assert_eq!(base_policy, changed_policy);
    assert_ne!(
        base.policy_bundle.policies[0].description,
        changed.policy_bundle.policies[0].description
    );
}

#[test]
fn reordering_independent_tools_does_not_change_policy_bundle_logic() {
    let first = simple_valid_source("refund", "same");
    let second = r#"
        tool verify_refund {
          args { case_id: string }
          result { eligible: boolean }
        }

        tool send_refund {
          args { case_id: string }
          result { refund_id: string }
        }

        agents { agent_a }

        policy policy_refund {
          description "same"
          when send_refund proposed
          require exists before event.step {
            agents ["agent_a"]
            match verify_refund completed
            where candidate.args.case_id == event.args.case_id
            where candidate.result.eligible == true
          }
          on pass allow
          on fail block
        }
    "#;

    let first = compile_sensys_source(&first, ctx()).unwrap();
    let second = compile_sensys_source(second, ctx()).unwrap();

    assert_eq!(first.policy_bundle, second.policy_bundle);
}

#[test]
fn canonical_cbor_hash_changes_when_predicate_operator_changes() {
    let source = simple_valid_source("refund", "same");
    let changed_source = source.replace(
        "where candidate.result.eligible == true",
        "where candidate.result.eligible != true",
    );

    let base = compile_sensys_source(&source, ctx()).unwrap();
    let changed = compile_sensys_source(&changed_source, ctx()).unwrap();

    assert_ne!(
        sha256_hex(&to_canonical_cbor(&base).unwrap()),
        sha256_hex(&to_canonical_cbor(&changed).unwrap())
    );
}
