use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn refund_source() -> &'static str {
    r#"SENSYS 1
TOOL verify_refund_candidate {
  ARGS { case_id: string }
  RESULT { eligible: boolean }
}
TOOL send_refund {
  ARGS { case_id: string amount: number }
  RESULT { refund_id: string }
}
POLICY refund_requires_verification {
  WHEN send_refund.PROPOSED
  LET verification = SELECT LATEST candidate
    FROM verify_refund_candidate.COMPLETED AS candidate
    WHERE candidate.args.case_id == event.args.case_id
    BEFORE event.step
  REQUIRE verification EXISTS
  REQUIRE verification.result.eligible
  ON PASS ALLOW
  ON FAIL BLOCK
}
"#
}

fn unique_temp_path(name: &str) -> PathBuf {
    let unique = format!(
        "sensys_engine_test_{}_{}_{}",
        name,
        std::process::id(),
        std::thread::current().name().unwrap_or("thread")
    );
    std::env::temp_dir().join(unique)
}

#[test]
fn compile_json_writes_debug_artifact() {
    let source_path = unique_temp_path("compile_json.sensys");
    let output_path = unique_temp_path("compile_json.json");
    fs::write(&source_path, refund_source()).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sensys"))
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
    assert!(artifact.contains("\"format\": \"sensys.core.v1\""), "{artifact}");
    assert!(artifact.contains("\"id\": \"refund_policy_bundle_v1\""), "{artifact}");
    assert!(artifact.contains("\"kind\": \"tool_proposed\""), "{artifact}");
    assert!(artifact.contains("\"refund_requires_verification\""));
}

#[test]
fn compile_cbor_prints_hash_that_hash_command_repeats() {
    let source_path = unique_temp_path("compile_cbor.sensys");
    let output_path = unique_temp_path("compile_cbor.sensysc");
    fs::write(&source_path, refund_source()).unwrap();

    let compile = Command::new(env!("CARGO_BIN_EXE_sensys"))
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

    let hash = Command::new(env!("CARGO_BIN_EXE_sensys"))
        .arg("hash")
        .arg(&output_path)
        .output()
        .unwrap();

    assert!(hash.status.success(), "stderr: {}", stderr(&hash));
    assert_eq!(stdout(&hash), compile_hash);
}

#[test]
fn cbor_without_output_path_fails() {
    let source_path = unique_temp_path("cbor_without_output.sensys");
    fs::write(&source_path, refund_source()).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sensys"))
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
    let source_path = unique_temp_path("semantic_error.sensys");
    fs::write(
        &source_path,
        refund_source().replace("verification.result.eligible", "verification.result.elgible"),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sensys"))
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

#[test]
fn incremental_stage_rejects_invalid_source_without_writing_output() {
    for text in [
        "tool a { args {} }".to_string(),
        "SENSYS 1 POLICY p { WHEN missing.PROPOSED REQUIRE TRUE ON PASS ALLOW ON FAIL BLOCK }".into(),
    ] {
        let source = unique_temp_path("invalid_incremental.sensys");
        let dest = unique_temp_path("invalid_incremental.json");
        fs::write(&source, text).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_sensys"))
            .arg("plan")
            .arg(source)
            .args(["--stage", "incremental", "--out"])
            .arg(&dest)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(!dest.exists());
    }
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

const CONFLICTING: &str = r#"SENSYS 1
TOOL send_refund { ARGS { amount: number } }
POLICY bulk_only { WHEN send_refund.PROPOSED REQUIRE event.args.amount >= 1000 ON PASS ALLOW ON FAIL BLOCK }
POLICY small_only { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }
"#;

#[test]
fn check_reports_warnings_with_exit_code_two() {
    let source = unique_temp_path("check_conflict.sensys");
    fs::write(&source, CONFLICTING).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_sensys")).arg("check").arg(&source).args(args).output().unwrap()
    };
    let text = run(&[]);
    assert_eq!(text.status.code(), Some(2), "{}", stderr(&text));
    let out = stdout(&text);
    assert!(out.contains("warning[conflicting-policies]: send_refund"), "{out}");
    assert!(out.contains("--> 3:"), "{out}");
    assert!(out.contains("bulk_only: REQUIRE event.args.amount >= 1000"), "{out}");
    let json = run(&["--format", "json"]);
    assert_eq!(json.status.code(), Some(2));
    let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["format"], "sensys.check.v1");
    assert_eq!(report["findings"][0]["kind"], "conflicting_policies");
    assert_eq!(report["findings"][0]["policies"], serde_json::json!(["bulk_only", "small_only"]));
    assert!(!run(&["--format", "xml"]).status.success());
    assert!(!run(&["--timeout", "10"]).status.success());
}

#[test]
fn check_passes_consistent_policies() {
    let source = unique_temp_path("check_ok.sensys");
    fs::write(&source, refund_source()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sensys")).arg("check").arg(&source).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).contains("No warnings."));
}

#[test]
fn compile_prints_warnings_to_stderr_and_still_succeeds() {
    let source = unique_temp_path("compile_warn.sensys");
    fs::write(&source, CONFLICTING).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sensys")).arg("compile").arg(&source).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stderr(&output).contains("warning[conflicting-policies]"), "{}", stderr(&output));
    let artifact: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(artifact["format"], "sensys.core.v1");
    assert_eq!(artifact["program"]["rules"].as_array().unwrap().len(), 2);

    let clean = unique_temp_path("compile_clean.sensys");
    fs::write(&clean, refund_source()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sensys")).arg("compile").arg(&clean).output().unwrap();
    assert!(output.status.success());
    assert!(stderr(&output).is_empty(), "{}", stderr(&output));
}

#[test]
fn compile_deny_warnings_fails_without_writing_output() {
    let source = unique_temp_path("deny_warn.sensys");
    let dest = unique_temp_path("deny_warn.json");
    fs::write(&source, CONFLICTING).unwrap();
    let _ = fs::remove_file(&dest);
    let output = Command::new(env!("CARGO_BIN_EXE_sensys"))
        .arg("compile")
        .arg(&source)
        .args(["--deny-warnings", "--out"])
        .arg(&dest)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("--deny-warnings"), "{}", stderr(&output));
    assert!(!dest.exists());

    let clean = unique_temp_path("deny_clean.sensys");
    fs::write(&clean, refund_source()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sensys"))
        .arg("compile")
        .arg(&clean)
        .args(["--deny-warnings", "--out"])
        .arg(&dest)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(dest.exists());
}

#[test]
fn compile_errors_render_with_source_and_suggestions() {
    let source = unique_temp_path("typos.sensys");
    fs::write(
        &source,
        "SENSYS 1\nTOOL pay { ARGS { amount: number } }\n\
         POLICY p { WHEN pay.PROPOSED REQUIRE event.args.ammount > 5 ON PASS ALLOW ON FAIL BLOCK }\n\
         POLICY q { WHEN pya.PROPOSED REQUIRE event.args.amount > 5 ON PASS ALLOW ON FAIL BLOCK }\n",
    )
    .unwrap();
    for command in ["compile", "check"] {
        let output = Command::new(env!("CARGO_BIN_EXE_sensys")).arg(command).arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let err = stderr(&output);
        assert!(err.contains("error: unknown field `ammount` in `event.args`"), "{err}");
        assert!(err.contains("3 | POLICY p { WHEN pay.PROPOSED REQUIRE event.args.ammount > 5"), "{err}");
        assert!(err.contains("= help: did you mean `amount`?"), "{err}");
        assert!(err.contains("error: unknown trigger tool `pya`"), "{err}");
        assert!(err.contains("(2 errors)"), "{err}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn eval_replays_traces_from_source_or_artifact() {
    let source = unique_temp_path("eval.sensys");
    let artifact = unique_temp_path("eval.json");
    let trace = unique_temp_path("eval.jsonl");
    let env = unique_temp_path("eval_env.json");
    fs::write(
        &source,
        "SENSYS 1\nTOOL pay { ARGS { user: string amount: number } RESULT {} }\nENV { limit: number = 100 }\n\
         POLICY cap { WHEN pay.PROPOSED\n\
           LET spent = SELECT SUM(p.args.amount) FROM pay.COMPLETED AS p WHERE p.args.user == event.args.user\n\
           REQUIRE spent + event.args.amount <= env.limit ON PASS ALLOW ON FAIL BLOCK }\n\
         POLICY gate { WHEN pay.PROPOSED WHERE event.args.amount > 0\n\
           REQUIRE event.args.amount < env.limit ON PASS ALLOW ON FAIL WARN }\n",
    )
    .unwrap();
    fs::write(
        &trace,
        r#"{"tool":"pay","step":1,"timestamp":1,"tool_call_id":"a1","run_id":"a","args":{"user":"u","amount":60}}
{"tool":"pay","status":"completed","step":2,"timestamp":2,"tool_call_id":"a1","run_id":"a","args":{"user":"u","amount":60},"result":{}}
{"tool":"pay","step":3,"timestamp":3,"tool_call_id":"a3","run_id":"a","args":{"user":"u","amount":50}}
{"tool":"wire","step":4,"timestamp":4,"tool_call_id":"a4","run_id":"a","args":{}}
"#,
    )
    .unwrap();
    fs::write(&env, r#"{"limit": 0}"#).unwrap();
    let sensys = || Command::new(env!("CARGO_BIN_EXE_sensys"));

    let text = sensys().arg("eval").arg(&source).arg(&trace).output().unwrap();
    assert!(text.status.success(), "{}", stderr(&text));
    let out = String::from_utf8_lossy(&text.stdout).to_string();
    assert!(out.starts_with("4 events, 1 sessions: 2 decided, 1 malformed, 1 appended, 0 rejected\ndecision: allow 1, block 2\n"), "{out}");
    assert!(out.contains(&format!("{}:3 session a step 3 (fail)", trace.display())), "{out}");
    assert!(out.contains("step 4: unknown tool `wire`"), "{out}");
    assert!(text.stderr.is_empty(), "{}", stderr(&text));

    // The compiled artifact gives the same report as the source.
    let compiled = sensys().arg("compile").arg(&source).arg("--out").arg(&artifact).output().unwrap();
    assert!(compiled.status.success(), "{}", stderr(&compiled));
    let json = |program: &PathBuf| {
        let output = sensys().arg("eval").arg(program).arg(&trace).args(["--format", "json"]).output().unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let report = json(&artifact);
    assert_eq!(report, json(&source));

    // The dbsp backend gives the same report, where the build has it.
    let dbsp = sensys().arg("eval").arg(&source).arg(&trace).args(["--format", "json", "--backend", "dbsp"]).output().unwrap();
    if cfg!(feature = "dbsp") {
        assert!(dbsp.status.success(), "{}", stderr(&dbsp));
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&dbsp.stdout).unwrap(), report);
    } else {
        assert!(stderr(&dbsp).contains("no dbsp backend"), "{}", stderr(&dbsp));
    }
    let unknown = sensys().arg("eval").arg(&source).arg(&trace).args(["--backend", "fast"]).output().unwrap();
    assert!(stderr(&unknown).contains("unknown backend `fast`"), "{}", stderr(&unknown));
    assert_eq!(report["rules"][0]["fail"], 1);
    assert_eq!(report["outputs"]["decision"]["block"], 2);

    // Deployment values: with limit 0 `gate` can never pass, and nothing does.
    let deployed = sensys().arg("eval").arg(&source).arg(&trace).arg("--env").arg(&env).output().unwrap();
    assert!(deployed.status.success());
    assert!(stderr(&deployed).contains("warning[never-passes]"), "{}", stderr(&deployed));
    assert!(String::from_utf8_lossy(&deployed.stdout).contains("decision: block 3\n"));

    // Errors: a bad environment, and a line that is not an event.
    fs::write(&env, r#"{"limit": "x"}"#).unwrap();
    let bad_env = sensys().arg("eval").arg(&source).arg(&trace).arg("--env").arg(&env).output().unwrap();
    assert_eq!(bad_env.status.code(), Some(1));
    assert!(stderr(&bad_env).contains("environment.limit"), "{}", stderr(&bad_env));
    fs::write(&trace, "{\"tool\": \"pay\"}\n").unwrap();
    let bad_line = sensys().arg("eval").arg(&source).arg(&trace).output().unwrap();
    assert_eq!(bad_line.status.code(), Some(1));
    assert!(stderr(&bad_line).contains(":1: "), "{}", stderr(&bad_line));
}

#[test]
fn explain_plan_says_how_each_query_runs() {
    let source = unique_temp_path("explain.sensys");
    fs::write(
        &source,
        "SENSYS 1\nTOOL pay { ARGS { user: string amount: number } RESULT {} }\nRUNTIME { MAX_LATENESS: 5s }\n\
         POLICY cap { WHEN pay.PROPOSED\n\
           LET spent = SELECT SUM(p.args.amount) FROM pay.COMPLETED AS p WHERE p.args.user == event.args.user\n\
           LET recent = SELECT COUNT() FROM pay.FAILED AS p WITHIN 10s\n\
           REQUIRE spent + recent <= 100 ON PASS ALLOW ON FAIL BLOCK }\n\
         POLICY gate { WHEN pay.PROPOSED REQUIRE event.args.amount < 50 ON PASS ALLOW ON FAIL WARN }\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sensys")).arg("explain-plan").arg(&source).output().unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "cap\n  spent\n    pay tool_completed: looked up by args.user; kept until the session closes\n    \
         answered from running totals (sum) when no row can fault\n  recent\n    \
         pay tool_failed: every row is read; kept for 15s behind the newest time\ngate\n  reads no history"
    );

    // A compiled artifact (what a Python program becomes) reads the same.
    let artifact = unique_temp_path("explain.json");
    let compiled = Command::new(env!("CARGO_BIN_EXE_sensys")).arg("compile").arg(&source).output().unwrap();
    fs::write(&artifact, &compiled.stdout).unwrap();
    for command in ["explain-plan", "check"] {
        let from_artifact = Command::new(env!("CARGO_BIN_EXE_sensys")).arg(command).arg(&artifact).output().unwrap();
        let from_source = Command::new(env!("CARGO_BIN_EXE_sensys")).arg(command).arg(&source).output().unwrap();
        assert_eq!(from_artifact.status.code(), from_source.status.code(), "{}", stderr(&from_artifact));
        assert_eq!(stdout(&from_artifact), stdout(&from_source));
    }
    fs::write(&artifact, "{\"format\": \"other\"}").unwrap();
    let unknown = Command::new(env!("CARGO_BIN_EXE_sensys")).arg("check").arg(&artifact).output().unwrap();
    assert_eq!(unknown.status.code(), Some(1));
    assert!(stderr(&unknown).contains("unsupported artifact format"), "{}", stderr(&unknown));

    fs::write(&source, "SENSYS 1\nPOLICY").unwrap();
    let bad = Command::new(env!("CARGO_BIN_EXE_sensys")).arg("explain-plan").arg(&source).output().unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(bad.stdout.is_empty());
}
