mod common;

use common::{ctx, refund_source};
use sensys_engine::{
    compile_sensys_source, sha256_hex, to_canonical_cbor, to_debug_json, CompiledSenSysBundleIr,
};
use std::collections::BTreeSet;

const EXPECTED_CBOR_SHA256: &str =
    "69f68b6975a75023e9fb452e3436e1ffc95f07f7e6a09946d776a39e7cceab09";

#[test]
fn debug_json_artifact_is_text_safe() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let json = to_debug_json(&compiled).unwrap();
    let json_text = String::from_utf8(json).unwrap();

    assert!(json_text.ends_with('\n'));
    assert!(json_text.contains("\"type\""));
    assert!(!json_text.contains("\"ty\""));
    assert!(json_text.contains("\"refund_requires_verification\""));
}

#[test]
fn canonical_cbor_round_trips_to_compiled_bundle() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let cbor = to_canonical_cbor(&compiled).unwrap();
    let decoded: CompiledSenSysBundleIr = cbor2::de::from_slice(&cbor).unwrap();

    assert_eq!(decoded, compiled);
}

#[test]
fn canonical_cbor_hash_fixture_is_stable() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let cbor = to_canonical_cbor(&compiled).unwrap();
    let hash = sha256_hex(&cbor);

    assert_eq!(hash, EXPECTED_CBOR_SHA256);
}

#[test]
fn canonical_cbor_hash_changes_when_policy_logic_changes() {
    let baseline = compile_sensys_source(refund_source(), ctx()).unwrap();
    let changed_source = refund_source().replace(
        "candidate.result.profile.risk_score >= env.min_risk_score",
        "candidate.result.profile.risk_score > env.min_risk_score",
    );
    let changed = compile_sensys_source(&changed_source, ctx()).unwrap();

    assert_ne!(
        sha256_hex(&to_canonical_cbor(&baseline).unwrap()),
        sha256_hex(&to_canonical_cbor(&changed).unwrap())
    );
}

#[test]
fn successful_compile_references_declared_tools_only() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let declared_tools = compiled
        .tool_registry
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect::<BTreeSet<_>>();

    for policy in &compiled.policy_bundle.policies {
        assert!(declared_tools.contains(policy.trigger.tool.as_str()));
        for requirement in &policy.requirements {
            assert!(declared_tools.contains(requirement.pattern.tool.as_str()));
        }
    }
}
