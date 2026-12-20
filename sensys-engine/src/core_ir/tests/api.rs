//! The JSON API (`crate::api`): drafts, the value codec and evaluation
//! agree with the in-crate paths.

use crate::api;
use crate::core_ir::io::encode_evaluation;
use crate::core_ir::tools::tool_input;
use crate::core_ir::{evaluate, CoreProgram, Registry};
use crate::frontend::{parse_sensys, validate_sensys, LoweringContext};
use crate::optimizer::reference::{Event, EventStatus, Input, Value};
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

/// `api::evaluate` agrees with the core evaluator whenever the input's JSON
/// decodes back to the same input. Random sweeps include wrongly typed
/// values that JSON cannot carry (a timestamp where a number is declared);
/// those are rejected or coerced. Returns whether the input round-tripped.
pub(crate) fn api_agrees(program: &str, core: &CoreProgram, input: &Input) -> bool {
    let text = input_json(input);
    let expected = tool_input(input);
    match crate::core_ir::io::decode_input(core, &serde_json::from_str(&text).unwrap()) {
        Ok(decoded) if decoded == expected => {}
        _ => return false,
    }
    let got: Json = serde_json::from_str(&api::evaluate(program, &text).unwrap()).unwrap();
    assert_eq!(
        got,
        encode_evaluation(&evaluate(core, &Registry::builtin(), &expected)),
        "input {text}"
    );
    true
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
    for (bad, why) in [
        (json!({}), "missing `amount`"),
        (json!({"amount": "x"}), "exact number"),
        (json!({"amount": 1, "extra": 1}), "no field `extra`"),
    ] {
        if let Ok(text) = decide(bad.clone()) {
            panic!("{bad} decoded: {text}");
        }
        assert!(decide(bad).unwrap_err().contains(why));
    }
}
