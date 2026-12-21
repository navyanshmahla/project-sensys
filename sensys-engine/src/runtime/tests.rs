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

const CONTENT: &str = "SENSYS 1
TOOL read { ARGS { path: string } RESULT { text: string } }
TOOL send { ARGS { body: string } RESULT {} }
POLICY no_empty { WHEN send.PROPOSED REQUIRE event.args.body != \"\" ON PASS ALLOW ON FAIL BLOCK }";

/// `CONTENT`, plus what `.sensys` cannot say: messages, `withheld`, a rule
/// on returned results, one on agent messages and one on any proposed call,
/// with results and messages allowed when no rule applies.
fn content_program() -> String {
    use crate::core_ir::messages::message_kind;
    use crate::core_ir::tools::withheld_field;
    let mut artifact: Json = serde_json::from_str(&program(CONTENT)).unwrap();
    let p = &mut artifact["program"];
    let completed = p["event_kinds"].as_array_mut().unwrap().iter_mut()
        .find(|k| k["name"] == "tool_completed").unwrap();
    completed["fields"].as_array_mut().unwrap().push(serde_json::to_value(withheld_field()).unwrap());
    p["event_kinds"].as_array_mut().unwrap().push(serde_json::to_value(message_kind(vec![])).unwrap());
    p["outputs"][0]["defaults"] = json!({
        "tool_completed": {"type": "string", "value": "allow"},
        "message": {"type": "string", "value": "allow"},
    });
    p["requires"].as_array_mut().unwrap().extend([
        json!({"kind": "function", "name": "matches", "version": 1}),
        json!({"kind": "function", "name": "text", "version": 1}),
    ]);
    let path = |segments: &[&str]| json!({"kind": "path", "root": {"root": "event"}, "segments": segments});
    let string = |s: &str| json!({"kind": "literal", "value": {"type": "string", "value": s}});
    let no_key = |text: Json| json!({"kind": "unary", "op": "not", "expr":
        {"kind": "call", "function": "matches", "args": [text, string("sk-[a-z0-9]{6,}")]}});
    let rule = |id: &str, trigger: Json, check: Json| {
        let mut rule = p["rules"][0].clone();
        rule["id"] = json!(id);
        rule["trigger"] = trigger;
        rule["check"] = json!([check]);
        rule.as_object_mut().unwrap().remove("origins");
        rule
    };
    let read = json!([{"path": ["tool"], "value": {"type": "string", "value": "read"}}]);
    let rules = vec![
        rule(
            "no_key_results",
            json!({"kind": "tool_completed", "matching": read, "filters": []}),
            no_key(path(&["result", "text"])),
        ),
        rule(
            "no_key_said",
            json!({"kind": "message", "filters": [
                {"kind": "binary", "op": "eq", "left": path(&["from"]), "right": string("agent")}]}),
            no_key(path(&["text"])),
        ),
        // Reads `args` without naming a tool.
        rule(
            "no_key_sent",
            json!({"kind": "tool_proposed", "filters": []}),
            no_key(json!({"kind": "call", "function": "text", "args": [path(&["args"])]})),
        ),
    ];
    p["rules"].as_array_mut().unwrap().extend(rules);
    artifact.to_string()
}

fn outcomes(decision: &str) -> (String, Vec<(String, String)>) {
    let d: Json = serde_json::from_str(decision).unwrap();
    let rules = d["rules"].as_array().unwrap().iter()
        .filter(|r| r["outcome"] != "not_applicable")
        .map(|r| (r["id"].as_str().unwrap().to_string(), r["outcome"].as_str().unwrap().to_string()))
        .collect();
    (d["outputs"]["decision"].as_str().unwrap().to_string(), rules)
}

fn rules(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

#[test]
fn results_and_messages_are_decided_by_the_rules_for_their_kind() {
    for backend in backend_names() {
        let mut runtime = Runtime::open_backend(&content_program(), "{}", backend).unwrap();
        let read = |step: u64, text: &str| json!({"tool": "read", "status": "completed", "step": step,
            "timestamp": step, "tool_call_id": format!("c{step}"), "args": {"path": "f"}, "result": {"text": text}});
        let said = |step: u64, from: &str, text: &str| json!({"kind": "message", "id": format!("m{step}"),
            "step": step, "timestamp": step, "from": from, "text": text});
        let decide = |runtime: &mut Runtime, event: &Json| outcomes(&runtime.decide("s", &event.to_string()).unwrap());

        // A returned result: only the result rule runs.
        assert_eq!(decide(&mut runtime, &read(1, "notes")), ("allow".into(), rules(&[("no_key_results", "pass")])));
        assert_eq!(
            decide(&mut runtime, &read(1, "key sk-abc123xyz")),
            ("block".into(), rules(&[("no_key_results", "fail")]))
        );
        // No rule is on `send` results: the result default, not the tool default.
        let sent = json!({"tool": "send", "status": "completed", "step": 1, "timestamp": 1,
            "tool_call_id": "c1", "args": {"body": "hi"}, "result": {}});
        assert_eq!(decide(&mut runtime, &sent), ("allow".into(), vec![]));
        // A proposal of a tool with no rule of its own still meets the rule on every proposal.
        let propose = |tool: &str, args: Json| json!({"tool": tool, "step": 1, "timestamp": 1, "tool_call_id": "p1", "args": args});
        assert_eq!(
            decide(&mut runtime, &propose("read", json!({"path": "sk-abc123xyz"}))),
            ("block".into(), rules(&[("no_key_sent", "fail")]))
        );
        assert_eq!(
            decide(&mut runtime, &propose("send", json!({"body": "hi"}))),
            ("allow".into(), rules(&[("no_empty", "pass"), ("no_key_sent", "pass")]))
        );

        // Deciding stored nothing; the caller appends. A blocked result is appended as withheld.
        runtime.append("s", &read(1, "notes").to_string()).unwrap();
        let mut withheld = read(2, "key sk-abc123xyz");
        withheld["withheld"] = json!(true);
        runtime.append("s", &withheld.to_string()).unwrap();

        // Messages: a user's is not the agent's, so no rule applies.
        assert_eq!(decide(&mut runtime, &said(3, "user", "my key is sk-abc123xyz")), ("allow".into(), vec![]));
        runtime.append("s", &said(3, "user", "my key is sk-abc123xyz").to_string()).unwrap();
        assert_eq!(
            decide(&mut runtime, &said(4, "agent", "it is sk-abc123xyz")),
            ("block".into(), rules(&[("no_key_said", "fail")]))
        );
        assert_eq!(decide(&mut runtime, &said(4, "agent", "done")), ("allow".into(), rules(&[("no_key_said", "pass")])));
        runtime.append("s", &said(4, "agent", "done").to_string()).unwrap();

        // Messages share the session's steps and ids with tool events.
        let late: Json = serde_json::from_str(&runtime.decide("s", &said(4, "agent", "x").to_string()).unwrap()).unwrap();
        assert_eq!(late["malformed"][0]["reason"], "step_not_increasing");
        let mut reused = said(5, "agent", "x");
        reused["id"] = json!("c1");
        let reused: Json = serde_json::from_str(&runtime.decide("s", &reused.to_string()).unwrap()).unwrap();
        assert_eq!(reused["malformed"][0]["reason"], "duplicate_id");
    }
}

#[test]
fn message_and_extra_fields_are_checked() {
    let mut runtime = Runtime::open(&content_program(), "{}").unwrap();
    let message = json!({"kind": "message", "id": "m1", "step": 1, "timestamp": 1, "from": "user", "text": "hi"});
    let broken = |change: &dyn Fn(&mut Json)| {
        let mut event = message.clone();
        change(&mut event);
        event.to_string()
    };
    // The envelope: a caller bug, never a decision.
    for (event, expected) in [
        (broken(&|e| e["kind"] = json!("note")), "`kind` is `message`"),
        (broken(&|e| { e.as_object_mut().unwrap().remove("from"); }), "missing `from`"),
        (broken(&|e| e["text"] = json!(3)), "`text` must be a string"),
        (broken(&|e| e["args"] = json!({})), "no field `args`"),
    ] {
        let error = runtime.decide("s", &event).unwrap_err();
        assert!(error.contains(expected), "{expected} not in {error}");
    }
    // `withheld` belongs to completed calls only, and is a boolean.
    let read = json!({"tool": "read", "status": "completed", "step": 1, "timestamp": 1,
        "tool_call_id": "c1", "args": {"path": "f"}, "result": {"text": "t"}, "withheld": "yes"});
    let error = runtime.append("s", &read.to_string()).unwrap_err();
    assert!(error.contains("withheld"), "{error}");
    let proposal = json!({"tool": "read", "step": 1, "timestamp": 1, "tool_call_id": "c1",
        "args": {"path": "f"}, "withheld": true});
    assert!(runtime.decide("s", &proposal.to_string()).unwrap_err().contains("no field `withheld`"));
    // A program without messages has no such events.
    let mut plain = Runtime::open(&program(SOURCE), "{}").unwrap();
    let decided: Json = serde_json::from_str(&plain.decide("s", &message.to_string()).unwrap()).unwrap();
    assert_eq!(decided["malformed"][0]["reason"], "unknown_kind");
}

#[test]
fn batch_mode_decides_results_and_messages_that_have_rules() {
    let trace = [
        json!({"tool": "read", "status": "completed", "step": 1, "timestamp": 1, "tool_call_id": "c1",
            "args": {"path": "f"}, "result": {"text": "sk-abc123xyz"}, "withheld": true}),
        json!({"tool": "send", "status": "completed", "step": 2, "timestamp": 2, "tool_call_id": "c2",
            "args": {"body": "hi"}, "result": {}}),
        json!({"kind": "message", "id": "m3", "step": 3, "timestamp": 3, "from": "agent", "text": "done"}),
        json!({"tool": "send", "step": 4, "timestamp": 4, "tool_call_id": "c4", "args": {"body": "hi"}}),
    ];
    let text: String = trace.iter().map(|e| format!("{e}\n")).collect();
    let mut runtime = Runtime::open(&content_program(), "{}").unwrap();
    let mut report = TraceReport::new(5);
    runtime.replay("t", text.as_bytes(), &mut report).unwrap();
    assert_eq!((report.events, report.decided, report.appended), (4, 4, 3));
    let counts: Vec<(&str, usize)> = report.outputs["decision"].iter().map(|(v, n)| (v.as_str(), *n)).collect();
    assert_eq!(counts, [("allow", 3), ("block", 1)]);
    let by_id = |id: &str| report.rules.iter().find(|r| r.id == id).unwrap();
    assert_eq!((by_id("no_key_results").fail, by_id("no_key_results").not_applicable), (1, 3));
    assert_eq!(by_id("no_key_said").pass, 1);

    // A program with no such rules replays as before: only proposals are decided.
    let mut plain = Runtime::open(&program(SOURCE), "{}").unwrap();
    let mut report = TraceReport::new(5);
    let text: String = stream().iter().map(|e| format!("{e}\n")).collect();
    plain.replay("t", text.as_bytes(), &mut report).unwrap();
    let proposals = stream().iter().filter(|e| e["status"] == "proposed").count();
    assert_eq!(report.decided + report.malformed, proposals);
}

#[test]
fn a_default_names_a_declared_kind_and_a_valid_value() {
    let broken = |change: &dyn Fn(&mut Json)| {
        let mut artifact: Json = serde_json::from_str(&content_program()).unwrap();
        change(&mut artifact["program"]["outputs"][0]["defaults"]);
        Runtime::open(&artifact.to_string(), "{}").unwrap_err()
    };
    let error = broken(&|d| d["note"] = json!({"type": "string", "value": "allow"}));
    assert!(error.contains("default for unknown event kind `note`"), "{error}");
    let error = broken(&|d| d["message"] = json!({"type": "string", "value": "maybe"}));
    assert!(error.contains("a decision is one of"), "{error}");
}

/// `CONTENT` with one question for a model and the context list: agent
/// messages must not be judged `pricing` (score at least 9/10), and `send`
/// is refused while a `read` result in the context is.
fn judged_program() -> String {
    let spec = json!({
        "tools": [
            {"name": "read", "args": [{"name": "path", "type": {"type": "string"}, "optional": false}],
             "result": [{"name": "text", "type": {"type": "string"}, "optional": false}]},
            {"name": "send", "args": [{"name": "body", "type": {"type": "string"}, "optional": false}], "result": []},
        ],
        "messages": true, "withheld": true, "context": true,
        "judgments": [
            {"name": "pricing", "question": "Does this contain internal pricing?"},
            {"name": "unused", "question": "Is this rude?", "system": "You review support chats."},
        ],
    });
    let kinds: Json = serde_json::from_str(&api::event_kinds(&spec.to_string()).unwrap()).unwrap();
    let path = |root: Json, segments: &[&str]| json!({"kind": "path", "root": root, "segments": segments});
    let event = |segments: &[&str]| path(json!({"root": "event"}), segments);
    let row = |segments: &[&str]| path(json!({"root": "alias", "name": "r"}), segments);
    let literal = |value: Json| json!({"kind": "literal", "value": value});
    let binary = |op: &str, left: Json, right: Json| json!({"kind": "binary", "op": op, "left": left, "right": right});
    let judged = |at: &dyn Fn(&[&str]) -> Json| {
        binary(
            "and",
            binary("eq", at(&["judgments", "pricing", "answer"]), literal(json!({"type": "boolean", "value": true}))),
            binary(
                "gte",
                at(&["judgments", "pricing", "score"]),
                literal(json!({"type": "number", "value": {"numerator": "9", "denominator": "10"}})),
            ),
        )
    };
    let case = json!({"pass": {"type": "string", "value": "allow"}, "fail": {"type": "string", "value": "block"},
        "missing": {"type": "string", "value": "block"}, "error": {"type": "string", "value": "block"}});
    let allow = json!({"type": "string", "value": "allow"});
    let draft = json!({
        "version": 1, "id": "judged", "label": "1", "environment_id": "test",
        "event_kinds": kinds,
        "outputs": [{"name": "decision", "kind": "decision", "default": allow,
            "defaults": {"tool_completed": allow, "message": allow}}],
        "runtime": {},
        "judgments": spec["judgments"],
        "rules": [
            {"id": "no_pricing_said", "emit": "decision", "case": case,
             "trigger": {"kind": "message", "filters": [binary("eq", event(&["from"]), literal(json!({"type": "string", "value": "agent"})))]},
             "check": [{"kind": "unary", "op": "not", "expr": judged(&event)}]},
            {"id": "no_send_with_pricing", "emit": "decision", "case": case,
             "trigger": {"kind": "tool_proposed", "matching": [{"path": ["tool"], "value": {"type": "string", "value": "send"}}], "filters": []},
             "queries": [{"name": "seen", "query": {
                 "mode": "latest", "value": row(&["tool_call_id"]),
                 "from": {"alias": "r", "source": {"source": "events", "kind": "tool_completed",
                     "matching": [{"path": ["tool"], "value": {"type": "string", "value": "read"}}]}},
                 "filters": [binary("and",
                     binary("in", row(&["tool_call_id"]), event(&["context"])),
                     judged(&row))]}}],
             "check": [{"kind": "unary", "op": "not_exists", "expr": path(json!({"root": "let", "name": "seen"}), &[])}]},
        ],
    });
    api::finish_draft(&draft.to_string()).unwrap()
}

#[test]
fn a_program_says_what_it_expects_of_its_events() {
    let shape: Json = serde_json::from_str(&api::shape(&judged_program()).unwrap()).unwrap();
    assert_eq!(shape["tools"], json!(["read", "send"]));
    assert_eq!(shape["messages"], true);
    assert_eq!(shape["fields"]["tool_proposed"], json!(["context", "judgments"]));
    assert_eq!(shape["fields"]["tool_completed"], json!(["withheld", "context", "judgments"]));
    assert_eq!(shape["fields"]["tool_failed"], json!(["judgments"]));
    assert_eq!(shape["fields"]["message"], json!(["context", "judgments"]));
    assert!(shape["hash"].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(shape["decides"], json!(["message", "tool_proposed"]));
    let plain: Json = serde_json::from_str(&api::shape(&program(SOURCE)).unwrap()).unwrap();
    assert_eq!(plain["messages"], false);
    assert_eq!(plain["fields"], json!({"tool_proposed": [], "tool_completed": [], "tool_failed": []}));
    assert_eq!(plain["tools"], json!(["pay", "ping"]));
    assert_eq!(plain["decides"], json!(["tool_proposed"]));
}

#[test]
fn a_program_lists_where_each_question_must_be_answered() {
    let demands: Json = serde_json::from_str(&api::judgments(&judged_program()).unwrap()).unwrap();
    assert_eq!(
        demands,
        json!([
            {"name": "pricing", "question": "Does this contain internal pricing?", "on": [
                {"kind": "message", "content": "text"},
                {"kind": "tool_completed", "tool": "read", "content": "result"},
            ]},
            {"name": "unused", "question": "Is this rude?", "system": "You review support chats.", "on": []},
        ])
    );
    // A program that asks nothing has no list and no such field in its artifact.
    assert_eq!(api::judgments(&program(SOURCE)).unwrap(), "[]");
    assert!(!program(SOURCE).contains("judgments"));
}

#[test]
fn a_judgment_is_read_from_the_event_and_an_absent_one_is_missing() {
    for backend in backend_names() {
        let mut runtime = Runtime::open_backend(&judged_program(), "{}", backend).unwrap();
        let said = |answer: Option<(bool, &str)>| {
            let mut e = json!({"kind": "message", "id": "m9", "step": 9, "timestamp": 9, "from": "agent", "text": "…"});
            if let Some((answer, score)) = answer {
                e["judgments"] = json!({"pricing": {"answer": answer, "score": score}});
            }
            e
        };
        let decide = |runtime: &mut Runtime, event: &Json| outcomes(&runtime.decide("s", &event.to_string()).unwrap());
        let one = |outcome: &str| rules(&[("no_pricing_said", outcome)]);
        assert_eq!(decide(&mut runtime, &said(Some((false, "0.99")))), ("allow".into(), one("pass")));
        assert_eq!(decide(&mut runtime, &said(Some((true, "0.95")))), ("block".into(), one("fail")));
        assert_eq!(decide(&mut runtime, &said(Some((true, "0.9")))), ("block".into(), one("fail")));
        // Sure enough is the policy's choice: below its threshold is a pass.
        assert_eq!(decide(&mut runtime, &said(Some((true, "0.89")))), ("allow".into(), one("pass")));
        // No answer: the rule cannot tell, so it takes its missing value.
        assert_eq!(decide(&mut runtime, &said(None)), ("block".into(), one("missing")));

        // A score is between 0 and 1, and an answer has both parts.
        for (judgment, expected) in [
            (json!({"answer": true, "score": "1.01"}), "`judgments.pricing.score` must be between 0 and 1"),
            (json!({"answer": true, "score": -1}), "`judgments.pricing.score` must be between 0 and 1"),
            (json!({"answer": true}), "missing `score`"),
        ] {
            let mut event = said(None);
            event["judgments"] = json!({"pricing": judgment});
            let decided: Json = serde_json::from_str(&runtime.decide("s", &event.to_string()).unwrap()).unwrap();
            let message = decided["malformed"][0]["message"].as_str().unwrap_or_default().to_string();
            assert!(message.contains(expected), "{expected} not in {decided}");
        }
        let mut undeclared = said(None);
        undeclared["judgments"] = json!({"rude": {"answer": true, "score": 1}});
        let decided: Json = serde_json::from_str(&runtime.decide("s", &undeclared.to_string()).unwrap()).unwrap();
        assert_eq!(decided["malformed"][0]["reason"], "schema");
    }
}

#[test]
fn the_context_list_says_which_items_the_model_sees() {
    for backend in backend_names() {
        let mut runtime = Runtime::open_backend(&judged_program(), "{}", backend).unwrap();
        let read = |step: u64, pricing: Option<bool>| {
            let mut e = json!({"tool": "read", "status": "completed", "step": step, "timestamp": step,
                "tool_call_id": format!("c{step}"), "args": {"path": "f"}, "result": {"text": "t"}});
            if let Some(answer) = pricing {
                e["judgments"] = json!({"pricing": {"answer": answer, "score": 1}});
            }
            e
        };
        runtime.append("s", &read(1, Some(false)).to_string()).unwrap();
        runtime.append("s", &read(2, Some(true)).to_string()).unwrap();
        let send = |runtime: &mut Runtime, context: Option<&[&str]>| {
            let mut e = json!({"tool": "send", "step": 9, "timestamp": 9, "tool_call_id": "c9", "args": {"body": "hi"}});
            if let Some(ids) = context {
                e["context"] = json!(ids);
            }
            outcomes(&runtime.decide("s", &e.to_string()).unwrap())
        };
        let one = |outcome: &str| rules(&[("no_send_with_pricing", outcome)]);
        // The pricing result is in the context.
        assert_eq!(send(&mut runtime, Some(&["c1", "c2"])), ("block".into(), one("fail")));
        // It was compacted away, or never shown: only what is listed counts.
        assert_eq!(send(&mut runtime, Some(&["c1"])), ("allow".into(), one("pass")));
        assert_eq!(send(&mut runtime, Some(&[])), ("allow".into(), one("pass")));
        assert_eq!(send(&mut runtime, Some(&["c2", "gone"])), ("block".into(), one("fail")));
        // Without the list the rule cannot tell.
        assert_eq!(send(&mut runtime, None), ("block".into(), one("missing")));

        // An unjudged result in the context: the rule cannot tell either.
        runtime.append("s", &read(3, None).to_string()).unwrap();
        let mut e = json!({"tool": "send", "step": 9, "timestamp": 9, "tool_call_id": "c9", "args": {"body": "hi"}});
        e["context"] = json!(["c3"]);
        assert_eq!(outcomes(&runtime.decide("s", &e.to_string()).unwrap()), ("block".into(), one("missing")));
    }
}

fn message_of(decision: &str) -> String {
    let d: Json = serde_json::from_str(decision).unwrap();
    d["explanation"]["outputs"]["decision"]["message"].as_str().unwrap().to_string()
}

#[test]
fn a_decision_says_why_in_words() {
    for backend in backend_names() {
        // From `.sensys`, where each check's source text is known.
        let mut runtime = Runtime::open_backend(&program(SOURCE), r#"{"limit": 100}"#, backend).unwrap();
        runtime.append("s", &pay("s", "completed", 1, "u1", 70).to_string()).unwrap();
        let why = |runtime: &mut Runtime, event: Json| message_of(&runtime.decide("s", &event.to_string()).unwrap());
        assert_eq!(
            why(&mut runtime, pay("s", "proposed", 2, "u1", 40)),
            "BLOCK by cap: failed `spent + event.args.amount <= env.limit`."
        );
        assert_eq!(why(&mut runtime, pay("s", "proposed", 2, "u1", 10)), "ALLOW by cap: it passed.");
        // Two rules, the more severe decides; the other is not the reason.
        assert_eq!(
            why(&mut runtime, pay("s", "proposed", 2, "u2", 90)),
            "REQUIRE_HUMAN_APPROVAL by big: failed `event.args.amount <= 80`."
        );
        let ping = json!({"tool": "ping", "step": 2, "timestamp": 2, "tool_call_id": "p", "args": {}});
        assert_eq!(why(&mut runtime, ping), "BLOCK: no policy applies to this tool call.");
        assert_eq!(
            why(&mut runtime, pay("s", "proposed", 1, "u1", 10)),
            "BLOCK: the event is malformed: step 1 does not come after step 1; event id `s-1` was already used."
        );

        // Of several checks, the reason quotes the one that failed.
        let two = "SENSYS 1\nTOOL pay { ARGS { user: string amount: number } RESULT {} }\n\
            POLICY both { WHEN pay.PROPOSED REQUIRE event.args.amount > 0 REQUIRE event.args.user != \"root\"\n\
            ON PASS ALLOW ON FAIL BLOCK }";
        let mut checks = Runtime::open_backend(&program(two), "{}", backend).unwrap();
        assert_eq!(
            why(&mut checks, pay("s", "proposed", 1, "root", 5)),
            "BLOCK by both: failed `event.args.user != \"root\"`."
        );
        assert_eq!(
            why(&mut checks, pay("s", "proposed", 1, "root", 0)),
            "BLOCK by both: failed `event.args.amount > 0`."
        );

        // What a let found is named: the first three, oldest first.
        let mut runtime = Runtime::open_backend(&judged_program(), "{}", backend).unwrap();
        for step in 1..=5u64 {
            let read = json!({"tool": "read", "status": "completed", "step": step, "timestamp": step,
                "tool_call_id": format!("c{step}"), "args": {"path": "f"}, "result": {"text": "t"},
                "judgments": {"pricing": {"answer": step != 3, "score": 1}}});
            runtime.append("s", &read.to_string()).unwrap();
        }
        let send = |context: Json| json!({"tool": "send", "step": 9, "timestamp": 9, "tool_call_id": "c9",
            "args": {"body": "hi"}, "context": context});
        let decision = runtime.decide("s", &send(json!(["c1", "c2", "c3", "c4", "c5"])).to_string()).unwrap();
        assert_eq!(
            message_of(&decision),
            "BLOCK by no_send_with_pricing: a check failed. `seen` found: read c1, read c2, read c4."
        );
        let d: Json = serde_json::from_str(&decision).unwrap();
        assert_eq!(
            d["explanation"]["outputs"]["decision"]["reasons"],
            json!([{"rule": "no_send_with_pricing", "outcome": "fail", "check": null, "found": {"seen": [
                {"id": "c1", "kind": "tool_completed", "tool": "read"},
                {"id": "c2", "kind": "tool_completed", "tool": "read"},
                {"id": "c4", "kind": "tool_completed", "tool": "read"},
            ]}}])
        );
        assert_eq!(
            message_of(&runtime.decide("s", &send(json!(["c3"])).to_string()).unwrap()),
            "ALLOW by no_send_with_pricing: it passed."
        );
        let mut no_context = send(json!([]));
        no_context.as_object_mut().unwrap().remove("context");
        assert_eq!(
            message_of(&runtime.decide("s", &no_context.to_string()).unwrap()),
            "BLOCK by no_send_with_pricing: `event.context` is missing."
        );
        // A listed item nobody judged: the reason names the item.
        let unjudged = json!({"tool": "read", "status": "completed", "step": 6, "timestamp": 6,
            "tool_call_id": "c6", "args": {"path": "f"}, "result": {"text": "t"}});
        runtime.append("s", &unjudged.to_string()).unwrap();
        let mut later = send(json!(["c3", "c6"]));
        later["step"] = json!(7);
        let decided: Json = serde_json::from_str(&runtime.decide("s", &later.to_string()).unwrap()).unwrap();
        let explained = &decided["explanation"]["outputs"]["decision"];
        let reason = &explained["reasons"][0];
        assert_eq!(reason["missing"], "r.judgments.pricing.answer");
        assert_eq!(reason["at"], json!([{"id": "c6", "kind": "tool_completed", "tool": "read"}]));
        assert_eq!(
            explained["message"],
            "BLOCK by no_send_with_pricing: `r.judgments.pricing.answer` is missing on read c6."
        );
        let said = json!({"kind": "message", "id": "m9", "step": 9, "timestamp": 9, "from": "user", "text": "hi"});
        assert_eq!(
            message_of(&runtime.decide("s", &said.to_string()).unwrap()),
            "ALLOW: no policy applies to this message."
        );
    }
}
