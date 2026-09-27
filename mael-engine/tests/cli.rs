mod common;

use common::{refund_source, unique_temp_path};
use std::fs;
use std::process::Command;

#[test]
fn compile_json_writes_debug_artifact() {
    let source_path = unique_temp_path("compile_json.mael");
    let output_path = unique_temp_path("compile_json.json");
    fs::write(&source_path, refund_source()).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_mael"))
        .arg("compile")
        .arg(&source_path)
        .arg("--format")
        .arg("json")
        .arg("--out")
        .arg(&output_path)
        .arg("--bundle-id")
        .arg("refund_policy_bundle_v1")
        .arg("--environment-id")
        .arg("customer_support_refunds_v1")
        .output()
        .unwrap();

    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let artifact = fs::read_to_string(&output_path).unwrap();
    assert!(artifact.contains("\"policy_bundle_id\": \"refund_policy_bundle_v1\""));
    assert!(artifact.contains("\"refund_requires_verification\""));
}

#[test]
fn compile_cbor_prints_hash_that_hash_command_repeats() {
    let source_path = unique_temp_path("compile_cbor.mael");
    let output_path = unique_temp_path("compile_cbor.maelc");
    fs::write(&source_path, refund_source()).unwrap();

    let compile = Command::new(env!("CARGO_BIN_EXE_mael"))
        .arg("compile")
        .arg(&source_path)
        .arg("--format")
        .arg("cbor")
        .arg("--out")
        .arg(&output_path)
        .arg("--bundle-id")
        .arg("refund_policy_bundle_v1")
        .arg("--environment-id")
        .arg("customer_support_refunds_v1")
        .arg("--print-hash")
        .output()
        .unwrap();

    assert!(compile.status.success(), "stderr: {}", stderr(&compile));
    let compile_hash = stdout(&compile);
    assert!(compile_hash.starts_with("sha256:"));

    let hash = Command::new(env!("CARGO_BIN_EXE_mael"))
        .arg("hash")
        .arg(&output_path)
        .output()
        .unwrap();

    assert!(hash.status.success(), "stderr: {}", stderr(&hash));
    assert_eq!(stdout(&hash), compile_hash);
}

#[test]
fn cbor_without_output_path_fails() {
    let source_path = unique_temp_path("cbor_without_output.mael");
    fs::write(&source_path, refund_source()).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_mael"))
        .arg("compile")
        .arg(&source_path)
        .arg("--format")
        .arg("cbor")
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(stderr(&output).contains("CBOR output requires `--out`"));
}

#[test]
fn semantic_error_exits_nonzero() {
    let source_path = unique_temp_path("semantic_error.mael");
    fs::write(
        &source_path,
        refund_source().replace("candidate.result.eligible", "candidate.result.elgible"),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_mael"))
        .arg("compile")
        .arg(&source_path)
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(stderr(&output).contains("unknown field `elgible`"));
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}
