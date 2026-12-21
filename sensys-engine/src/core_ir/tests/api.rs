//! The JSON API (`crate::api`): drafts, the value codec and evaluation
//! agree with the in-crate paths.

use crate::api;
use crate::core_ir::io::{decode_input, encode_evaluation, Decoded};
use crate::core_ir::tools::tool_input;
use crate::core_ir::{decide, CoreProgram, Registry};
use crate::frontend::{parse_sensys, validate_sensys, LoweringContext};
use crate::oracle::{Event, EventStatus, Input, Value};
use serde_json::{json, Map, Value as Json};

fn ctx() -> LoweringContext {
    LoweringContext {
        policy_bundle_id: "api".into(),
        version: "1".into(),
        environment_id: "test".into(),
    }
}

fn docs() -> String {
    let doc = include_str!("../../../../internal/docs/sensys-examples.mdx");
    doc.split("```sensys")
        .skip(1)
        .map(|b| b.split("```").next().unwrap())
        .collect()
}

pub(crate) fn artifact(program: &CoreProgram) -> String {
    json!({ "format": crate::CORE_FORMAT, "program": program }).to_string()
}

/// A value as API input: exact numbers and times as strings, MISSING left out.
fn plain(value: &Value) -> Option<Json> {
    Some(match value {
        Value::Missing => return None,
        Value::Null => Json::Null,
        Value::Boolean(b) => json!(b),
        Value::String(s) => json!(s),
        // Integers as JSON numbers, so they never pass for strings.
        Value::Number(n) => match (i64::try_from(n.numerator()), n.denominator() == &1.into()) {
            (Ok(i), true) => json!(i),
            _ => json!(format!("{}/{}", n.numerator(), n.denominator())),
        },
        Value::Timestamp(t) | Value::Duration(t) => match i64::try_from(t) {
            Ok(i) => json!(i),
            Err(_) => json!(t.to_string()),
        },
        Value::Array(items) => Json::Array(
            items
                .iter()
                .map(|v| plain(v).unwrap_or(Json::Null))
                .collect(),
        ),
        Value::Record(fields) => Json::Object(
            fields
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), plain(v)?)))
                .collect(),
        ),
    })
}

fn event_json(e: &Event) -> Json {
    let mut out = Map::new();
    out.insert("tool".into(), json!(e.tool));
    let status = match e.status {
        EventStatus::Proposed => "proposed",
        EventStatus::Completed => "completed",
        EventStatus::Failed => "failed",
    };
    out.insert("status".into(), json!(status));
    out.insert("step".into(), json!(e.step));
    out.insert("timestamp".into(), json!(e.timestamp.to_string()));
    out.insert("tool_call_id".into(), json!(e.tool_call_id));
    for (key, value) in &e.payload {
        if key == "metadata" {
            if let Value::Record(meta) = value {
                for k in ["agent_id", "run_id"] {
                    if let Some(v) = meta.get(k).and_then(plain) {
                        out.insert(k.into(), v);
                    }
                }
            }
        } else if let Some(v) = plain(value) {
            out.insert(key.clone(), v);
        }
    }
    Json::Object(out)
}

pub(crate) fn input_json(input: &Input) -> String {
    json!({
        "event": event_json(&input.event),
        "history": input.history.iter().map(event_json).collect::<Vec<_>>(),
        "environment": plain(&input.environment),
    })
    .to_string()
}

/// `api::evaluate` agrees with `decide` whenever the input's JSON decodes
/// back to the same input. Random sweeps include wrongly typed values that
/// JSON cannot carry (a timestamp where a number is declared); those are
/// rejected or coerced. Returns whether the input round-tripped and its
/// rules ran (an admitted history and a well-formed event).
pub(crate) fn api_agrees(program: &str, core: &CoreProgram, input: &Input) -> bool {
    let text = input_json(input);
    let expected = tool_input(input);
    match decode_input(core, &serde_json::from_str(&text).unwrap()) {
        Ok(Decoded::Input(decoded)) if *decoded == expected => {}
        _ => return false,
    }
    let got = api::evaluate(program, &text);
    match decide(core, &Registry::builtin(), &expected) {
        Err(_) => {
            assert!(got.is_err(), "input {text}");
            false
        }
        Ok(evaluation) => {
            let got: Json = serde_json::from_str(&got.unwrap()).unwrap();
            assert_eq!(
                got,
                encode_evaluation(core, &Registry::builtin(), Some(&expected.event), &evaluation),
                "input {text}"
            );
            evaluation.malformed.is_empty()
        }
    }
}

#[test]
fn drafts_round_trip_through_json() {
    let source = docs();
    let validated = validate_sensys(parse_sensys(&source).unwrap()).unwrap();
    let draft = crate::frontend::lower_core::lower_draft(&validated, ctx(), &source).unwrap();
    let text = serde_json::to_string(&draft).unwrap();
    let finished = api::finish_draft(&text).unwrap();
    assert_eq!(
        finished,
        api::compile_source(&source, "docs.sensys", ctx()).unwrap()
    );
    // Artifacts load back unchanged, and CBOR matches `Compiled`.
    let compiled = crate::Compiled::from_source(&source, ctx()).unwrap();
    assert_eq!(
        api::to_cbor(&finished).unwrap(),
        compiled.to_cbor().unwrap()
    );
    let program: Json = serde_json::from_str(&finished).unwrap();
    assert_eq!(
        api::strip_origins(&program["program"].to_string()).unwrap(),
        api::strip_origins(&finished).unwrap()
    );
}

#[test]
fn draft_errors_name_the_query() {
    let draft = json!({
        "version": 1, "id": "d", "label": "1", "environment_id": "e",
        "event_kinds": serde_json::from_str::<Json>(&api::tool_event_kinds(r#"[{"name":"pay","args":[],"result":[]}]"#).unwrap()).unwrap(),
        "outputs": [{"name": "decision", "kind": "decision", "default": {"type": "string", "value": "block"}}],
        "runtime": {"malformed": {}},
        "rules": [{
            "id": "r",
            "trigger": {"kind": "tool_proposed", "matching": [], "filters": []},
            "queries": [{"name": "n", "query": {
                "mode": "all",
                "value": {"kind": "call", "function": "@count", "args": []},
                "from": {"source": {"source": "tool", "tool": "pay", "status": "completed"}, "alias": "p"}}}],
            "check": [],
            "case": {"pass": {"type": "string", "value": "allow"}, "fail": {"type": "string", "value": "block"},
                     "missing": {"type": "string", "value": "block"}, "error": {"type": "string", "value": "block"}},
            "emit": "decision",
            "origins": {"lets": {"n": {"file": "policy.py", "line": 7, "column": 5, "text": "n = ..."}}}
        }]
    });
    let errors: Json =
        serde_json::from_str(&api::finish_draft(&draft.to_string()).unwrap_err()).unwrap();
    assert_eq!(errors[0]["query"], "n");
    assert_eq!(
        (errors[0]["file"].as_str(), errors[0]["line"].as_u64()),
        (Some("policy.py"), Some(7))
    );
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("requires scalar SELECT"),
        "{errors}"
    );

    let mut unknown = draft.clone();
    unknown["rules"][0]["nope"] = json!(1);
    assert!(api::finish_draft(&unknown.to_string())
        .unwrap_err()
        .contains("unknown field"));
}

#[test]
fn decoding_is_exact_and_strict() {
    let source = "SENSYS 1
TOOL pay { ARGS { amount: number note: string? } RESULT {} }
ENV { limit: number = 2.5 }
POLICY p { WHEN pay.PROPOSED REQUIRE event.args.amount <= env.limit ON PASS ALLOW ON FAIL BLOCK }";
    let program = api::compile_source(source, "p.sensys", ctx()).unwrap();
    let decide = |args: Json| {
        let input = json!({"event": {"tool": "pay", "step": 1, "timestamp": 5, "tool_call_id": "c1", "args": args}});
        api::evaluate(&program, &input.to_string())
    };
    let outcome = |args: Json| -> String {
        let r: Json = serde_json::from_str(&decide(args).unwrap()).unwrap();
        r["outputs"]["decision"].as_str().unwrap().to_string()
    };
    assert_eq!(outcome(json!({"amount": 2.5})), "allow");
    assert_eq!(outcome(json!({"amount": "5/2"})), "allow");
    assert_eq!(outcome(json!({"amount": 2.500001})), "block");
    assert_eq!(outcome(json!({"amount": 0.1, "note": null})), "allow");
    // A number keeps every digit of its JSON text; nothing passes through a
    // float. This one is above the limit by 1e-22.
    let exact = |amount: &str| -> Json {
        let input = format!(
            r#"{{"event": {{"tool": "pay", "step": 1, "timestamp": 5, "tool_call_id": "c1", "args": {{"amount": {amount}}}}}}}"#
        );
        serde_json::from_str(&api::evaluate(&program, &input).unwrap()).unwrap()
    };
    assert_eq!(exact("2.5000000000000000000001")["outputs"]["decision"], "block");
    assert_eq!(exact("2.5000000000000000000000")["outputs"]["decision"], "allow");
    assert_eq!(exact("-123456789012345678901234567890")["outputs"]["decision"], "allow");
    // Exponents are not exact decimal text, so they are refused.
    assert_eq!(exact("1e0")["malformed"][0]["reason"], "schema");
    // A schema violation is a malformed event: the malformed decision
    // (BLOCK by default), the reason, and no rule ran.
    for (bad, why) in [
        (json!({}), "missing `amount`"),
        (json!({"amount": "x"}), "exact number"),
        (json!({"amount": 1, "extra": 1}), "no field `extra`"),
    ] {
        let r: Json = serde_json::from_str(&decide(bad.clone()).unwrap()).unwrap();
        assert_eq!(r["outputs"]["decision"], "block", "{bad}");
        assert_eq!(r["malformed"][0]["reason"], "schema", "{bad}");
        assert!(r["malformed"][0]["message"].as_str().unwrap().contains(why), "{r}");
        assert_eq!(r["rules"][0]["outcome"], "error");
        assert_eq!(r["rules"][0]["fault"]["error"], "malformed event");
    }
}

#[test]
fn admission_and_explanations() {
    let source = "SENSYS 1
TOOL pay { ARGS { amount: number } RESULT {} }
TOOL ping { ARGS {} RESULT {} }
AGENTS { teller }
RUNTIME { MALFORMED_EVENT: REQUIRE_HUMAN_APPROVAL MAX_LATENESS: 10ns }
POLICY small { WHEN pay.PROPOSED REQUIRE event.args.amount <= 10 ON PASS ALLOW ON FAIL WARN }
POLICY tiny { WHEN pay.PROPOSED REQUIRE event.args.amount <= 5 ON PASS ALLOW ON FAIL BLOCK }";
    let program = api::compile_source(source, "p.sensys", ctx()).unwrap();
    let event = |tool: &str, status: &str, step: u64, time: i64, id: &str| -> Json {
        let mut e = json!({"tool": tool, "status": status, "step": step, "timestamp": time,
                           "tool_call_id": id, "args": {}, "agent_id": "teller"});
        if tool == "pay" {
            e["args"] = json!({"amount": 7});
        }
        if status == "completed" {
            e["result"] = json!({});
        }
        e
    };
    let run = |event: Json, history: Vec<Json>| -> Result<Json, String> {
        let input = json!({"event": event, "history": history});
        api::evaluate(&program, &input.to_string()).map(|t| serde_json::from_str(&t).unwrap())
    };
    let history = || vec![event("ping", "completed", 1, 100, "a"), event("ping", "completed", 2, 90, "b")];

    // Rules ran: `small` passed to allow, `tiny` failed to block.
    let ok = run(event("pay", "proposed", 3, 95, "c"), history()).unwrap();
    assert_eq!(ok["malformed"], json!([]));
    assert_eq!(
        ok["explanation"]["outputs"]["decision"],
        json!({"value": "block", "deciding": ["tiny"], "overridden": ["small"],
               "defaulted": false, "conflict": true,
               "reasons": [{"rule": "tiny", "outcome": "fail", "check": "event.args.amount <= 5"}],
               "message": "BLOCK by tiny: failed `event.args.amount <= 5`."})
    );
    assert_eq!(ok["explanation"]["notes"], json!([]));

    // No rule applies: the default decided.
    let unmatched = run(event("ping", "proposed", 3, 95, "c"), history()).unwrap();
    assert_eq!(
        unmatched["explanation"]["outputs"]["decision"],
        json!({"value": "block", "deciding": [], "overridden": [], "defaulted": true, "conflict": false,
               "reasons": [], "message": "BLOCK: no policy applies to this tool call."})
    );

    // An unlisted or absent agent is only noted.
    let mut stranger = event("pay", "proposed", 3, 95, "c");
    stranger["agent_id"] = json!("mallory");
    let noted = run(stranger.clone(), history()).unwrap();
    assert_eq!(noted["outputs"], ok["outputs"]);
    assert_eq!(noted["explanation"]["notes"], json!([{"note": "unknown_agent", "agent_id": "mallory"}]));
    stranger.as_object_mut().unwrap().remove("agent_id");
    assert_eq!(
        run(stranger, history()).unwrap()["explanation"]["notes"],
        json!([{"note": "unknown_agent", "agent_id": null}])
    );

    // Malformed decided events: the declared malformed value, no rule ran.
    for (bad, reason) in [
        (event("pay", "proposed", 2, 95, "c"), "step_not_increasing"),
        (event("pay", "proposed", 3, 95, "a"), "duplicate_id"),
        (event("pay", "proposed", 3, 89, "c"), "late"),
        (event("wire", "proposed", 3, 95, "c"), "unknown_variant"),
    ] {
        let r = run(bad.clone(), history()).unwrap();
        assert_eq!(r["malformed"][0]["reason"], reason, "{r}");
        assert_eq!(r["outputs"]["decision"], "require_human_approval");
        let explained = &r["explanation"]["outputs"]["decision"];
        assert_eq!(explained["deciding"], json!([]), "{r}");
        assert_eq!(explained["defaulted"], false);
        assert!(r["rules"].as_array().unwrap().iter().all(|rule| rule["outcome"] == "error"));
    }
    // Exactly `max_lateness` behind the newest timestamp is still on time.
    assert_eq!(run(event("pay", "proposed", 3, 90, "c"), history()).unwrap()["malformed"], json!([]));

    // A history that could not have been admitted is an error.
    for (bad, why) in [
        (vec![event("ping", "completed", 2, 100, "a"), event("ping", "completed", 2, 100, "b")], "history[1]: step 2"),
        (vec![event("ping", "completed", 1, 100, "a"), event("ping", "completed", 2, 100, "a")], "already used"),
        (vec![event("ping", "completed", 1, 100, "a"), event("ping", "completed", 2, 80, "b")], "max_lateness"),
        (vec![event("wire", "completed", 1, 100, "a")], "history[0]: unknown tool `wire`"),
    ] {
        let error = run(event("pay", "proposed", 9, 100, "z"), bad).unwrap_err();
        assert!(error.contains(why), "{error}");
    }
    // A broken envelope is an error too, never a decision.
    let mut envelope = event("pay", "proposed", 3, 95, "c");
    envelope.as_object_mut().unwrap().remove("step");
    assert!(run(envelope, history()).unwrap_err().contains("`step`"));
}
