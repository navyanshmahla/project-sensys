//! Sessions agree with `decide` on the full history, and batch reports
//! count what happened.

use super::reference::ReferenceBackend;
use super::{Backend, Context, Runtime, TraceReport};
use crate::core_ir::{decide, CoreInput, CoreProgram, Registry};
use crate::api;
use crate::frontend::LoweringContext;
use serde_json::{json, Value as Json};

/// Feeds `input`'s history to a fresh backend and decides its event: the
/// result must be `decide` on the whole input. A history event the reference
/// rejects must be refused with the same reasons, and then nothing more is
/// compared. Returns whether the rules ran.
pub(crate) fn backend_agrees(
    mut backend: Box<dyn Backend>,
    program: &CoreProgram,
    input: &CoreInput,
) -> bool {
    let cx = Context {
        program: program.clone(),
        registry: Registry::builtin(),
        environment: input.environment.clone(),
    };
    let expected = decide(program, &cx.registry, input);
    for (index, event) in input.history.iter().enumerate() {
        if let Err(reasons) = backend.append(&cx, "s", event.clone()) {
            let rejected = expected.expect_err("the backend refused an admitted event");
            assert_eq!((rejected.index, rejected.reasons), (index, reasons));
            return false;
        }
        // Another session's events never leak into this one.
        if index == 0 {
            backend.append(&cx, "other", event.clone()).unwrap();
        }
    }
    let expected = expected.expect("the backend admitted a rejected history");
    assert_eq!(backend.decide(&cx, "s", &input.event), expected);
    // Deciding stores nothing.
    assert_eq!(backend.decide(&cx, "s", &input.event), expected);
    expected.malformed.is_empty()
}

pub(crate) fn reference() -> Box<dyn Backend> {
    Box::new(ReferenceBackend::default())
}

/// Every backend this build has, by name.
pub(crate) fn backends(program: &CoreProgram) -> Vec<(&'static str, Box<dyn Backend>)> {
    #[cfg(feature = "dbsp")]
    let dbsp: Vec<(&str, Box<dyn Backend>)> =
        vec![("dbsp", Box::new(super::dbsp::backend::DbspBackend::new(program, &Registry::builtin()).unwrap()))];
    #[cfg(not(feature = "dbsp"))]
    let dbsp = {
        let _ = program;
        Vec::new()
    };
    std::iter::once(("reference", reference())).chain(dbsp).collect()
}

const SOURCE: &str = "SENSYS 1
TOOL pay { ARGS { user: string amount: number } RESULT {} }
TOOL ping { ARGS {} RESULT {} }
ENV { limit: number = 100 }
POLICY cap { WHEN pay.PROPOSED
  LET spent = SELECT SUM(p.args.amount) FROM pay.COMPLETED AS p WHERE p.args.user == event.args.user
  REQUIRE spent + event.args.amount <= env.limit ON PASS ALLOW ON FAIL BLOCK }
POLICY big { WHEN pay.PROPOSED WHERE event.args.amount > 50
  REQUIRE event.args.amount <= 80 ON PASS WARN ON FAIL REQUIRE_HUMAN_APPROVAL }";

fn program(source: &str) -> String {
    let ctx = LoweringContext {
        policy_bundle_id: "rt".into(),
        version: "1".into(),
        environment_id: "test".into(),
    };
    api::compile_source(source, "rt.sensys", ctx).unwrap()
}

fn pay(run: &str, status: &str, step: u64, user: &str, amount: i64) -> Json {
    let mut e = json!({"tool": "pay", "status": status, "step": step, "timestamp": step,
        "tool_call_id": format!("{run}-{step}"), "run_id": run, "args": {"user": user, "amount": amount}});
    if status == "completed" {
        e["result"] = json!({});
    }
    e
}

/// A deterministic mixed stream over two sessions.
fn stream() -> Vec<Json> {
    let mut events = Vec::new();
    for step in 1..=40u64 {
        let run = if step % 3 == 0 { "b" } else { "a" };
        let user = if step % 4 == 0 { "u2" } else { "u1" };
        let status = ["proposed", "completed", "failed"][(step % 5 % 3) as usize];
        events.push(pay(run, status, step, user, (step as i64 * 7) % 60));
    }
    events
}

/// The backends `Runtime::open_backend` has in this build.
fn backend_names() -> Vec<&'static str> {
    if cfg!(feature = "dbsp") {
        vec!["reference", "dbsp"]
    } else {
        vec!["reference"]
    }
}

#[test]
fn backends_are_chosen_by_name() {
    let program = program(SOURCE);
    for name in backend_names() {
        Runtime::open_backend(&program, "{}", name).unwrap();
    }
    assert!(Runtime::open_backend(&program, "{}", "fast").unwrap_err().contains("unknown backend `fast`"));
    if !cfg!(feature = "dbsp") {
        let error = Runtime::open_backend(&program, "{}", "dbsp").unwrap_err();
        assert!(error.contains("no dbsp backend"), "{error}");
    }
}

#[test]
fn sessions_agree_with_decide_on_the_full_history() {
    for name in backend_names() {
        sessions_agree(name);
    }
}

fn sessions_agree(backend: &str) {
    let program = program(SOURCE);
    let mut runtime = Runtime::open_backend(&program, r#"{"limit": 150}"#, backend).unwrap();
    let mut histories: std::collections::BTreeMap<String, Vec<Json>> = Default::default();
    let mut decided = 0;
    for event in stream() {
        let run = event["run_id"].as_str().unwrap().to_string();
        let history = histories.entry(run.clone()).or_default();
        if event["status"] == "proposed" {
            let input = json!({"event": event, "history": history, "environment": {"limit": 150}});
            let expected = api::evaluate(&program, &input.to_string()).unwrap();
            assert_eq!(runtime.decide(&run, &event.to_string()).unwrap(), expected, "{event}");
            decided += 1;
        } else {
            runtime.append(&run, &event.to_string()).unwrap();
            history.push(event);
        }
    }
    assert!(decided >= 10);
    // Sessions are separate: a closed one starts again from nothing.
    let probe = pay("a", "proposed", 99, "u1", 10).to_string();
    let before: Json = serde_json::from_str(&runtime.decide("a", &probe).unwrap()).unwrap();
    runtime.close_session("a");
    let after: Json = serde_json::from_str(&runtime.decide("a", &probe).unwrap()).unwrap();
    assert_eq!(before["outputs"]["decision"], "block");
    assert_eq!(after["outputs"]["decision"], "allow");
}

#[test]
fn refused_events_change_nothing() {
    let mut runtime = Runtime::open(&program(SOURCE), "{}").unwrap();
    runtime.append("s", &pay("s", "completed", 5, "u1", 60).to_string()).unwrap();
    let probe = pay("s", "proposed", 9, "u1", 40).to_string();
    let before = runtime.decide("s", &probe).unwrap();
    for (bad, why) in [
        (pay("s", "completed", 5, "u1", 1), "step 5 does not come after step 5"),
        (json!({"tool": "nope", "status": "completed", "step": 6, "timestamp": 6, "tool_call_id": "x", "args": {}, "result": {}}), "unknown tool"),
        (pay("s", "proposed", 6, "u1", 1), "decided, not appended"),
    ] {
        let error = runtime.append("s", &bad.to_string()).unwrap_err();
        assert!(error.contains(why), "{error}");
    }
    assert_eq!(runtime.decide("s", &probe).unwrap(), before);
    assert!(runtime.decide("s", "{").unwrap_err().contains("invalid JSON"));
}

#[test]
fn the_environment_is_validated_and_checked_once() {
    let program = program(SOURCE);
    assert!(Runtime::open(&program, r#"{"limit": "lots"}"#).unwrap_err().contains("limit"));
    assert!(Runtime::open(&program, r#"{"nope": 1}"#).unwrap_err().contains("nope"));
    // `cap` reads a let, so the checker cannot judge it. `gate` only reads
    // the event and env: with limit 0 it can never pass.
    let gated = program_with_gate();
    let kinds = |env: &str| -> Vec<String> {
        let runtime = Runtime::open(&gated, env).unwrap();
        runtime.warnings().findings.iter().map(|f| format!("{:?}", f.kind)).collect()
    };
    assert_eq!(kinds(r#"{"limit": 10}"#), Vec::<String>::new());
    assert_eq!(kinds("{}"), Vec::<String>::new());
    assert_eq!(kinds(r#"{"limit": 0}"#), ["NeverPasses"]);
}

fn program_with_gate() -> String {
    program(
        "SENSYS 1
TOOL pay { ARGS { amount: number } RESULT {} }
ENV { limit: number = 100 }
POLICY gate { WHEN pay.PROPOSED WHERE event.args.amount > 0
  REQUIRE event.args.amount < env.limit ON PASS ALLOW ON FAIL BLOCK }",
    )
}

#[test]
fn batch_reports_count_outcomes() {
    let mut trace: Vec<String> = [
        pay("a", "proposed", 1, "u1", 60),  // cap pass, big pass (warn)
        pay("a", "completed", 2, "u1", 60),
        pay("b", "proposed", 1, "u1", 90),  // other session: cap pass, big fail
        pay("a", "proposed", 3, "u1", 50),  // cap fail (110 > 100), big n/a
        pay("a", "completed", 2, "u1", 5),  // rejected: step
        pay("a", "proposed", 2, "u1", 5),   // malformed: step
    ]
    .iter()
    .map(Json::to_string)
    .collect();
    trace.insert(2, String::new()); // blank lines are skipped
    let text = trace.join("\n");

    // Every backend gives the same report.
    let reports: Vec<String> = backend_names()
        .into_iter()
        .map(|name| {
            let mut runtime = Runtime::open_backend(&program(SOURCE), "{}", name).unwrap();
            let mut report = TraceReport::new(1);
            runtime.replay("t.jsonl", text.as_bytes(), &mut report).unwrap();
            report.to_json()
        })
        .collect();
    assert!(reports.iter().all(|r| *r == reports[0]));

    let mut runtime = Runtime::open(&program(SOURCE), "{}").unwrap();
    let mut report = TraceReport::new(1);
    runtime.replay("t.jsonl", text.as_bytes(), &mut report).unwrap();
    let json: Json = serde_json::from_str(&report.to_json()).unwrap();
    assert_eq!(
        (report.events, report.sessions, report.decided, report.malformed, report.appended, report.rejected),
        (6, 2, 3, 1, 1, 1)
    );
    assert_eq!(json["outputs"]["decision"], json!({"block": 2, "require_human_approval": 1, "warn": 1}));
    assert_eq!(report.conflicts, 2); // allow vs warn, allow vs require_human_approval
    assert_eq!(
        json["rules"][0],
        json!({"id": "cap", "not_applicable": 0, "pass": 2, "fail": 1, "missing": 0, "error": 0, "deciding": 1,
               "examples": [{"trace": "t.jsonl", "line": 5, "session": "a", "step": 3, "tool_call_id": "a-3", "outcome": "fail"}]})
    );
    assert_eq!(
        (report.rules[1].not_applicable, report.rules[1].pass, report.rules[1].fail, report.rules[1].deciding),
        (1, 1, 1, 2)
    );
    assert_eq!(json["rejected_examples"][0]["line"], 6);
    assert_eq!(json["malformed_examples"][0]["reasons"][0]["reason"], "step_not_increasing");
    let rendered = report.render_text();
    assert!(rendered.starts_with("6 events, 2 sessions: 3 decided, 1 malformed, 1 appended, 1 rejected\n"), "{rendered}");
    assert!(rendered.contains("cap did not pass, first at:\n  t.jsonl:5 session a step 3 (fail)"), "{rendered}");

    // A line that is not an event stops the replay and names the line.
    let mut report = TraceReport::new(1);
    let error = runtime.replay("bad.jsonl", "{\"tool\": 1}\n".as_bytes(), &mut report).unwrap_err();
    assert!(error.starts_with("bad.jsonl:1: "), "{error}");
}
