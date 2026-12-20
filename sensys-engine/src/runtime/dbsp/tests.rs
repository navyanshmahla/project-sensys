use super::data::{decode, encode, encode_key, Stored};
use crate::core_ir::CoreEvent;
use crate::core_ir::value::{Exact, Value};
use dbsp::typed_batch::IndexedZSetReader;
use dbsp::utils::Tup2;
use dbsp::{OrdIndexedZSet, OutputHandle, RootCircuit, Runtime, ZSetHandle};
use num_bigint::BigInt;
use proptest::prelude::*;
use std::collections::BTreeMap;

fn big() -> impl Strategy<Value = BigInt> {
    prop_oneof![
        any::<i8>().prop_map(BigInt::from),
        any::<i128>().prop_map(BigInt::from),
        any::<i128>().prop_map(|n| BigInt::from(n) * BigInt::from(u64::MAX) * 255),
    ]
}

fn value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Missing),
        Just(Value::Null),
        any::<bool>().prop_map(Value::Boolean),
        (big(), big()).prop_filter_map("zero denominator", |(n, d)| Exact::new(n, d).ok().map(Value::Number)),
        "[a-c\u{e9}]{0,3}".prop_map(Value::String),
        big().prop_map(Value::Timestamp),
        big().prop_map(Value::Duration),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map("[a-c]{0,2}", inner, 0..4).prop_map(Value::Record),
        ]
    })
}

proptest! {
    #[test]
    fn values_round_trip(v in value()) {
        prop_assert_eq!(decode(&encode(&v)), Some(v));
    }

    /// Bytes are equal exactly when values are: bytes can be keys.
    #[test]
    fn bytes_are_canonical(a in value(), b in value()) {
        prop_assert_eq!(a == b, encode(&a) == encode(&b));
    }

    /// A key of several values never collides with a different tuple.
    #[test]
    fn keys_are_unambiguous(a in prop::collection::vec(value(), 0..3), b in prop::collection::vec(value(), 0..3)) {
        prop_assert_eq!(a == b, encode_key(&a) == encode_key(&b));
    }

    #[test]
    fn truncated_or_padded_bytes_do_not_decode(v in value(), cut in 0usize..64) {
        let bytes = encode(&v);
        if cut < bytes.len() {
            prop_assert_eq!(decode(&bytes[..cut]), None);
        }
        let mut padded = bytes;
        padded.push(0);
        prop_assert_eq!(decode(&padded), None);
    }
}

#[test]
fn equal_numbers_have_equal_bytes() {
    let half = |n: i32, d: i32| encode(&Value::Number(Exact::new(n, d).unwrap()));
    assert_eq!(half(1, 2), half(-2, -4));
    assert_ne!(half(1, 2), half(-1, 2));
    assert_ne!(encode(&Value::number(1)), encode(&Value::Timestamp(1.into())));
    assert_ne!(encode(&Value::String("1".into())), encode(&Value::number(1)));
}

fn event(step: u64, user: &str, amount: i64) -> CoreEvent {
    CoreEvent {
        kind: "tool_completed".into(),
        step,
        time: BigInt::from(step) * 1_000_000_000,
        id: format!("c{step}"),
        value: Value::record([("user", Value::String(user.into())), ("amount", Value::number(amount))]),
    }
}

#[test]
fn stored_events_round_trip_at_any_time() {
    let mut e = event(7, "u", 3);
    assert_eq!(Stored::new("s", &e).event("tool_completed"), Some(e.clone()));
    e.time = BigInt::from(i128::MIN) * BigInt::from(1000);
    assert_eq!(Stored::new("s", &e).event("tool_completed"), Some(e));
}

type ByUser = OrdIndexedZSet<Tup2<String, Vec<u8>>, Stored>;

fn by_user(circuit: &mut RootCircuit) -> anyhow::Result<(ZSetHandle<Stored>, OutputHandle<ByUser>)> {
    let (rows, input) = circuit.add_input_zset::<Stored>();
    let indexed = rows.map_index(|row| {
        let user = match row.event("tool_completed").map(|e| e.value) {
            Some(Value::Record(mut fields)) => fields.remove("user").unwrap_or(Value::Missing),
            _ => Value::Missing,
        };
        (Tup2(row.session.clone(), encode_key(&[user])), row.clone())
    });
    Ok((input, indexed.output()))
}

/// Our row type works as DBSP data: it is indexed by a key computed from its
/// decoded value, deltas come out per transaction, and retraction removes.
#[test]
fn rows_flow_through_a_circuit() {
    let (mut circuit, (input, output)) = Runtime::init_circuit(1, by_user).unwrap();
    let mut view: BTreeMap<(String, Vec<u8>), Vec<u64>> = BTreeMap::new();
    let step = |circuit: &mut dbsp::DBSPHandle, view: &mut BTreeMap<(String, Vec<u8>), Vec<u64>>| {
        circuit.transaction().unwrap();
        for (Tup2(session, key), row, weight) in output.consolidate().iter() {
            let rows = view.entry((session, key)).or_default();
            if weight > 0 {
                rows.push(row.step);
            } else {
                rows.retain(|s| *s != row.step);
            }
        }
    };
    for (session, e) in [("a", event(1, "u1", 5)), ("a", event(2, "u2", 6)), ("b", event(1, "u1", 7)), ("a", event(3, "u1", 8))] {
        input.push(Stored::new(session, &e), 1);
        step(&mut circuit, &mut view);
    }
    let key = |session: &str, user: &str| (session.to_string(), encode_key(&[Value::String(user.into())]));
    assert_eq!(view[&key("a", "u1")], [1, 3]);
    assert_eq!(view[&key("a", "u2")], [2]);
    assert_eq!(view[&key("b", "u1")], [1]);
    input.push(Stored::new("a", &event(1, "u1", 5)), -1);
    step(&mut circuit, &mut view);
    assert_eq!(view[&key("a", "u1")], [3]);
    circuit.kill().unwrap();
}

// ---- The backend against the reference ----

use super::compile::{compile, Retention};
use serde_json::{json, Value as Json};

const POLICIES: &str = "SENSYS 1
TOOL pay { ARGS { user: string? amount: number note: string? tip: number? } RESULT {} }
TOOL verify { ARGS { user: string } RESULT { ok: boolean } }
ENV { limit: number = 100 }
RUNTIME { MAX_LATENESS: 20s }
POLICY cap { WHEN pay.PROPOSED
  LET spent = SELECT SUM(p.args.amount) FROM pay.COMPLETED AS p WHERE p.args.user == event.args.user
  REQUIRE spent + event.args.amount <= env.limit ON PASS ALLOW ON FAIL BLOCK }
POLICY burst { WHEN pay.PROPOSED
  LET recent = SELECT COUNT() FROM pay.COMPLETED AS p
    WHERE event.args.user == p.args.user AND p.args.amount > 5 WITHIN 4 STEPS
  REQUIRE recent < 2 ON PASS ALLOW ON FAIL WARN }
POLICY lately { WHEN pay.PROPOSED
  LET total = SELECT SUM(p.args.amount) FROM pay.COMPLETED AS p WITHIN 30s
  REQUIRE total <= 80 ON PASS ALLOW ON FAIL REQUIRE_HUMAN_APPROVAL }
POLICY verified { WHEN pay.PROPOSED
  LET v = SELECT LATEST v FROM verify.COMPLETED AS v WHERE v.args.user == event.args.user BEFORE event.step
  REQUIRE v EXISTS REQUIRE v.result.ok ON PASS ALLOW ON FAIL BLOCK }
POLICY failures { WHEN verify.PROPOSED
  LET f = SELECT COUNT() FROM pay.FAILED AS p WHERE p.args.user == event.args.user WITHIN 40s
  REQUIRE f == 0 ON PASS ALLOW ON FAIL BLOCK }
POLICY flaky { WHEN verify.PROPOSED
  LET n = SELECT COUNT() FROM pay.FAILED AS p WITHIN 3 STEPS
  REQUIRE n < 2 ON PASS ALLOW ON FAIL WARN }
POLICY noted { WHEN verify.PROPOSED
  LET n = SELECT COUNT() FROM verify.FAILED AS x
    JOIN pay.COMPLETED AS p ON p.args.user == x.args.user
    WHERE x.args.user == event.args.user
  LET flagged = SELECT COUNT() FROM pay.COMPLETED AS p
    WHERE p.args.note == \"hold\" AND p.args.user == event.args.user
  REQUIRE n + flagged < 3 ON PASS ALLOW ON FAIL BLOCK }
POLICY tips { WHEN verify.PROPOSED
  LET t = SELECT { tips: SUM(p.args.tip) paid: SUM(p.args.amount) calls: COUNT() }
    FROM pay.COMPLETED AS p WHERE event.args.user == p.args.user
  LET checks = SELECT COUNT() FROM verify.COMPLETED AS v WHERE v.args.user == event.args.user
  REQUIRE checks < 4
  REQUIRE t.tips + t.paid < 60 + t.calls ON PASS ALLOW ON FAIL WARN }";

fn artifact(source: &str) -> String {
    let ctx = crate::frontend::LoweringContext {
        policy_bundle_id: "rt".into(),
        version: "1".into(),
        environment_id: "test".into(),
    };
    crate::api::compile_source(source, "rt.sensys", ctx).unwrap()
}

#[test]
fn the_plan_keys_and_bounds_what_it_can() {
    let program = crate::api::load(&artifact(POLICIES)).unwrap();
    let plan = compile(&program, &crate::core_ir::Registry::builtin());
    let seen: Vec<(String, Option<String>, String)> = plan
        .relations
        .iter()
        .map(|r| (r.kind.clone(), r.path.as_ref().map(|p| p.join(".")), format!("{:?}", r.retention)))
        .collect();
    let row = |kind: &str, path: Option<&str>, retention: &str| {
        (kind.to_string(), path.map(String::from), retention.to_string())
    };
    assert_eq!(
        seen,
        [
            // cap (no window) and burst (4 steps) read the same rows: keep them all.
            row("tool_completed", Some("args.user"), "Forever"),
            // lately (30s) and the join in noted (no window).
            row("tool_completed", None, "Forever"),
            // verified.
            row("tool_completed", Some("args.user"), "Forever"),
            // failures: 40s plus 20s of lateness.
            row("tool_failed", Some("args.user"), "Nanos(60000000000)"),
            row("tool_failed", None, "Steps(3)"),
            // The joined scans in noted: a key needs `Filter(Scan)`.
            row("tool_failed", None, "Forever"),
            // The first conjunct is the key, even against a literal.
            row("tool_completed", Some("args.note"), "Forever"),
        ]
    );
    let probes: Vec<Vec<(bool, bool)>> = plan
        .rules
        .iter()
        .map(|uses| uses.iter().map(|u| (u.probe.is_some(), u.anchor.is_some())).collect())
        .collect();
    let (keyed, anchored, all) = ((true, false), (true, true), (false, false));
    assert_eq!(
        probes,
        [vec![keyed], vec![keyed], vec![all], vec![anchored], vec![keyed], vec![all], vec![all, all, keyed], vec![keyed, keyed]]
    );
    assert_eq!(Retention::Steps(3).widest(Retention::Steps(9)), Retention::Steps(9));
    assert_eq!(Retention::Steps(3).widest(Retention::Nanos(9.into())), Retention::Forever);

    // Running totals: cap's sum, and all of tips. burst has a second
    // condition and a window, noted a join and a second condition.
    type Calls = Vec<(String, Option<usize>)>;
    let totals: Vec<Vec<Calls>> = plan
        .totals
        .iter()
        .map(|rule| {
            let calls = |t: &super::compile::Total| t.calls.iter().map(|c| (c.function.clone(), c.sum)).collect();
            rule.iter().map(calls).collect()
        })
        .collect();
    let call = |function: &str, sum: Option<usize>| (function.to_string(), sum);
    assert_eq!(
        totals,
        [
            vec![vec![call("sum", Some(0))]],
            vec![],
            vec![],
            vec![],
            vec![],
            vec![],
            vec![],
            vec![vec![call("sum", Some(1)), call("sum", Some(0)), call("count", None)], vec![call("count", None)]],
        ]
    );
    assert_eq!(plan.relations[0].sums, [["args", "amount"], ["args", "tip"]]);
}

/// Windows bound what is kept, and closing a session frees it.
#[test]
fn rows_outside_every_window_are_dropped() {
    use crate::runtime::{Backend, Context};
    let source = "SENSYS 1
TOOL pay { ARGS { amount: number } RESULT {} }
RUNTIME { MAX_LATENESS: 5s }
POLICY steps { WHEN pay.PROPOSED
  LET n = SELECT COUNT() FROM pay.COMPLETED AS p WITHIN 5 STEPS
  REQUIRE n < 100 ON PASS ALLOW ON FAIL BLOCK }
POLICY time { WHEN pay.PROPOSED
  LET n = SELECT COUNT() FROM pay.FAILED AS p WITHIN 10s
  REQUIRE n < 100 ON PASS ALLOW ON FAIL BLOCK }";
    let program = crate::api::load(&artifact(source)).unwrap();
    let mut backend = super::backend::DbspBackend::new(&program, &crate::core_ir::Registry::builtin()).unwrap();
    let cx = Context {
        program,
        registry: crate::core_ir::Registry::builtin(),
        environment: Value::record([]),
    };
    let pay = |status: &str, step: u64| {
        let mut event = json!({"tool": "pay", "status": status, "step": step,
            "timestamp": step * 1_000_000_000, "tool_call_id": format!("c{step}"), "args": {"amount": 1}});
        if status == "completed" {
            event["result"] = json!({});
        }
        crate::core_ir::io::decode_event(&cx.program, &event, false).ok().unwrap()
    };
    for step in 1..=200 {
        let status = if step % 2 == 0 { "completed" } else { "failed" };
        for session in ["a", "b"] {
            backend.append(&cx, session, pay(status, step)).unwrap();
        }
    }
    // Per session: completed steps 196, 198, 200 (a decision at 201 reaches
    // back to 196); failed rows no older than 200s - 15s (185..=199, odd).
    assert_eq!(backend.held(), 2 * (3 + 8));
    backend.close("a");
    assert_eq!(backend.held(), 3 + 8);
    backend.close("b");
    assert_eq!(backend.held(), 0);
}

#[derive(Debug, Clone)]
struct Move {
    session: usize,
    /// 0 decide, 1 complete, 2 fail, 3 close.
    action: usize,
    verify: bool,
    user: Option<usize>,
    amount: i64,
    /// Zero repeats the last step, which must be refused.
    step: u64,
    seconds: i64,
}

fn moves() -> impl Strategy<Value = Vec<Move>> {
    let one = (
        0usize..2,
        prop_oneof![4 => Just(0usize), 5 => Just(1usize), 2 => Just(2usize), 1 => Just(3usize)],
        prop::bool::weighted(0.3),
        prop::option::weighted(0.85, 0usize..3),
        0i64..70,
        prop_oneof![1 => Just(0u64), 9 => 1u64..4],
        -30i64..25,
    )
        .prop_map(|(session, action, verify, user, amount, step, seconds)| Move {
            session,
            action,
            verify,
            user,
            amount,
            step,
            seconds,
        });
    prop::collection::vec(one, 1..60)
}

/// Runs `moves` through both backends. Every answer must be the same, down
/// to each let's value. Returns how many decisions ran rules, and how many
/// aggregates running totals answered.
fn same_answers(program: &str, environment: &str, moves: &[Move]) -> (usize, u64) {
    same_answers_across_restarts(program, environment, moves, &[])
}

/// `same_answers`, where the DBSP backend keeps a store and, before each
/// move listed in `restarts`, checkpoints, shuts down and reopens.
fn same_answers_across_restarts(
    program: &str,
    environment: &str,
    moves: &[Move],
    restarts: &[usize],
) -> (usize, u64) {
    use crate::runtime::{Backend, Context};
    let store = tempfile::tempdir().unwrap();
    let program = crate::api::load(program).unwrap();
    let environment: Json = serde_json::from_str(environment).unwrap();
    let cx = Context {
        environment: crate::core_ir::io::decode_environment(&program, Some(&environment)).unwrap(),
        registry: crate::core_ir::Registry::builtin(),
        program,
    };
    let mut reference = crate::runtime::tests::reference();
    let open = || match restarts {
        [] => super::backend::DbspBackend::new(&cx.program, &cx.registry).unwrap(),
        _ => super::backend::DbspBackend::open(&cx.program, &cx.registry, store.path()).unwrap(),
    };
    let mut dbsp = open();
    let mut clocks = [(0u64, 100i64), (0u64, 100i64)];
    let mut ran = 0;
    for (index, m) in moves.iter().enumerate() {
        if restarts.contains(&index) {
            dbsp.checkpoint().unwrap();
            drop(dbsp);
            dbsp = open();
        }
        let name = ["a", "b"][m.session];
        if m.action == 3 {
            reference.close(name);
            dbsp.close(name);
            clocks[m.session] = (0, 100);
            continue;
        }
        let (last, newest) = clocks[m.session];
        let (step, time) = (last + m.step, newest + m.seconds);
        let user = m.user.map(|u| format!("u{u}"));
        let mut event = if m.verify {
            json!({"tool": "verify", "args": {"user": user.unwrap_or("u0".into())}})
        } else {
            let mut args = json!({"amount": m.amount});
            if m.amount % 4 != 0 {
                args["note"] = json!(if m.amount % 8 < 4 { "hold" } else { "ok" });
            }
            if m.amount % 7 != 0 {
                args["tip"] = json!(m.amount as f64 / 4.0);
            }
            if let Some(user) = user {
                args["user"] = json!(user);
            }
            json!({"tool": "pay", "args": args})
        };
        event["step"] = json!(step);
        event["timestamp"] = json!(time * 1_000_000_000);
        event["tool_call_id"] = json!(format!("{name}{index}"));
        event["status"] = json!(["proposed", "completed", "failed"][m.action]);
        if m.action == 1 {
            event["result"] = if m.verify { json!({"ok": m.amount % 3 != 0}) } else { json!({}) };
        }
        let decoded = crate::core_ir::io::decode_event(&cx.program, &event, m.action == 0).ok().unwrap();
        if m.action == 0 {
            let expected = reference.decide(&cx, name, &decoded);
            assert_eq!(dbsp.decide(&cx, name, &decoded), expected, "move {index}: {event}");
            ran += usize::from(expected.malformed.is_empty());
        } else {
            let expected = reference.append(&cx, name, decoded.clone());
            assert_eq!(dbsp.append(&cx, name, decoded), expected, "move {index}: {event}");
            if expected.is_ok() {
                clocks[m.session] = (step, newest.max(time));
            }
        }
    }
    (ran, dbsp.answered())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]
    #[test]
    fn the_backend_decides_like_the_reference(moves in moves(), limit in 0i64..200) {
        let program = artifact(POLICIES);
        same_answers(&program, &json!({"limit": limit}).to_string(), &moves);
    }
}

#[test]
fn the_differential_test_reaches_decisions() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let program = artifact(POLICIES);
    let mut runner = TestRunner::deterministic();
    let (mut ran, mut answered) = (0, 0);
    for _ in 0..120 {
        let moves = moves().new_tree(&mut runner).unwrap().current();
        let (rules, totals) = same_answers(&program, "{}", &moves);
        ran += rules;
        answered += totals;
    }
    assert!(ran > 100, "only {ran} decisions ran rules");
    assert!(answered > 100, "running totals answered only {answered} aggregates");
}

/// Decision and append cost as a session's history grows. Not a test:
/// `cargo test --release --features dbsp -- --ignored --nocapture scaling`.
#[test]
#[ignore]
fn scaling() {
    use std::time::Instant;
    let source = "SENSYS 1
TOOL pay { ARGS { user: string amount: number } RESULT {} }
ENV { limit: number = 1000000000 }
RUNTIME { MAX_LATENESS: 5s }
POLICY cap { WHEN pay.PROPOSED
  LET spent = SELECT SUM(p.args.amount) FROM pay.COMPLETED AS p WHERE p.args.user == event.args.user
  REQUIRE spent + event.args.amount <= env.limit ON PASS ALLOW ON FAIL BLOCK }
POLICY burst { WHEN pay.PROPOSED
  LET recent = SELECT COUNT() FROM pay.FAILED AS p WITHIN 20 STEPS
  REQUIRE recent < 10 ON PASS ALLOW ON FAIL WARN }";
    let program = artifact(source);
    let event = |status: &str, step: u64| {
        let mut e = json!({"tool": "pay", "status": status, "step": step, "timestamp": step * 1_000_000,
            "tool_call_id": format!("c{step}"), "args": {"user": format!("u{}", step % 1000), "amount": 3}});
        if status == "completed" {
            e["result"] = json!({});
        }
        e.to_string()
    };
    println!("{:>9} {:>10} {:>14} {:>14}", "backend", "history", "append", "decide");
    for backend in ["reference", "dbsp"] {
        for size in [1_000u64, 10_000, 100_000] {
            let mut runtime = crate::runtime::Runtime::open_backend(&program, "{}", backend).unwrap();
            let started = Instant::now();
            for step in 1..=size {
                let status = if step % 5 == 0 { "failed" } else { "completed" };
                runtime.append("s", &event(status, step)).unwrap();
            }
            let append = started.elapsed() / size as u32;
            let rounds = if backend == "reference" { 20 } else { 2000 };
            let started = Instant::now();
            for round in 0..rounds {
                runtime.decide("s", &event("proposed", size + 1 + round)).unwrap();
            }
            println!("{backend:>9} {size:>10} {append:>14.2?} {:>14.2?}", started.elapsed() / rounds as u32);
        }
    }
}

/// Running totals answer only when no row could have faulted.
#[test]
fn totals_stand_in_only_for_rows_that_cannot_fault() {
    use crate::runtime::{Backend, Context};
    let source = "SENSYS 1
TOOL pay { ARGS { user: string? tip: number? } RESULT {} }
POLICY tips { WHEN pay.PROPOSED
  LET t = SELECT SUM(p.args.tip) FROM pay.COMPLETED AS p WHERE p.args.user == event.args.user
  REQUIRE t < 10 ON PASS ALLOW ON FAIL BLOCK }";
    let program = crate::api::load(&artifact(source)).unwrap();
    let cx = Context {
        registry: crate::core_ir::Registry::builtin(),
        environment: Value::record([]),
        program,
    };
    let mut reference = crate::runtime::tests::reference();
    let mut dbsp = super::backend::DbspBackend::new(&cx.program, &cx.registry).unwrap();
    let mut step = 0;
    let mut outcomes = Vec::new();
    let mut pay = |status: &str, args: Json| {
        step += 1;
        let mut event = json!({"tool": "pay", "status": status, "step": step, "timestamp": step,
            "tool_call_id": format!("c{step}"), "args": args});
        if status == "completed" {
            event["result"] = json!({});
        }
        let event = crate::core_ir::io::decode_event(&cx.program, &event, status == "proposed").ok().unwrap();
        if status == "completed" {
            reference.append(&cx, "s", event.clone()).unwrap();
            dbsp.append(&cx, "s", event).unwrap();
        } else {
            let expected = reference.decide(&cx, "s", &event);
            assert_eq!(dbsp.decide(&cx, "s", &event), expected);
            outcomes.push((format!("{:?}", expected.rules[0].outcome), dbsp.answered()));
        }
    };
    pay("completed", json!({"user": "a", "tip": 4}));
    pay("completed", json!({"user": "a", "tip": 2.5}));
    pay("completed", json!({"user": "b", "tip": 9}));
    pay("proposed", json!({"user": "a"})); // 6.5, from the total
    pay("proposed", json!({"user": "c"})); // no rows: nothing to stand in for
    pay("completed", json!({"user": "a"})); // a row without a tip
    pay("proposed", json!({"user": "a"})); // the sum faults, so the rows decide
    pay("proposed", json!({"user": "b"})); // b is unaffected: from the total
    pay("completed", json!({"tip": 1})); // a row without a user
    pay("proposed", json!({"user": "b"})); // the filter faults on it
    let seen: Vec<(&str, u64)> = outcomes.iter().map(|(outcome, answered)| (outcome.as_str(), *answered)).collect();
    assert_eq!(seen, [("Pass", 1), ("Pass", 1), ("Missing", 1), ("Pass", 2), ("Missing", 2)]);
}

// ---- Checkpoints ----

proptest! {
    #![proptest_config(ProptestConfig::with_cases(40))]
    /// Checkpoint, shut down, reopen, continue: the same answers as a run
    /// that never stopped.
    #[test]
    fn a_restored_backend_continues_where_it_stopped(
        moves in moves(),
        restarts in prop::collection::vec(0usize..60, 1..4),
    ) {
        same_answers_across_restarts(&artifact(POLICIES), "{}", &moves, &restarts);
    }
}

#[test]
fn a_store_holds_one_program_up_to_its_last_checkpoint() {
    use crate::runtime::Runtime as Sessions;
    let source = "SENSYS 1
TOOL pay { ARGS { user: string amount: number } RESULT {} }
POLICY cap { WHEN pay.PROPOSED
  LET spent = SELECT SUM(p.args.amount) FROM pay.COMPLETED AS p WHERE p.args.user == event.args.user
  REQUIRE spent + event.args.amount <= 100 ON PASS ALLOW ON FAIL BLOCK }";
    let program = artifact(source);
    let store = tempfile::tempdir().unwrap();
    let pay = |status: &str, step: u64, amount: u64| {
        let mut e = json!({"tool": "pay", "status": status, "step": step, "timestamp": step,
            "tool_call_id": format!("c{step}"), "args": {"user": "u", "amount": amount}});
        if status == "completed" {
            e["result"] = json!({});
        }
        e.to_string()
    };
    let decision = |runtime: &mut Sessions, step: u64, amount: u64| -> Json {
        serde_json::from_str(&runtime.decide("s", &pay("proposed", step, amount)).unwrap()).unwrap()
    };

    let mut runtime = Sessions::open_stored(&program, "{}", store.path()).unwrap();
    runtime.append("s", &pay("completed", 1, 60)).unwrap();
    runtime.checkpoint().unwrap();
    runtime.append("s", &pay("completed", 2, 30)).unwrap();
    assert_eq!(decision(&mut runtime, 3, 20)["outputs"]["decision"], "block"); // 60 + 30 + 20
    drop(runtime);

    // Step 2 came after the checkpoint, so it is gone; step 1 is not.
    let mut runtime = Sessions::open_stored(&program, "{}", store.path()).unwrap();
    assert_eq!(decision(&mut runtime, 3, 20)["outputs"]["decision"], "allow"); // 60 + 20
    assert_eq!(decision(&mut runtime, 1, 20)["malformed"][0]["reason"], "step_not_increasing");
    runtime.append("s", &pay("completed", 2, 30)).unwrap();
    // A second checkpoint replaces the first.
    runtime.checkpoint().unwrap();
    drop(runtime);
    let kept = std::fs::read_dir(store.path().join("dbsp")).unwrap().filter(|e| e.as_ref().unwrap().path().is_dir());
    assert_eq!(kept.count(), 1, "the first checkpoint was not removed");
    let mut runtime = Sessions::open_stored(&program, "{}", store.path()).unwrap();
    assert_eq!(decision(&mut runtime, 3, 20)["outputs"]["decision"], "block");
    // Ids seen before the checkpoint are still refused.
    let repeated = pay("proposed", 9, 1).replace("\"c9\"", "\"c1\"");
    let again: Json = serde_json::from_str(&runtime.decide("s", &repeated).unwrap()).unwrap();
    assert_eq!(again["malformed"][0]["reason"], "duplicate_id");
    drop(runtime);

    // Another program's state is refused, and left alone.
    let other = artifact(&source.replace("<= 100", "<= 500"));
    let error = Sessions::open_stored(&other, "{}", store.path()).unwrap_err();
    assert!(error.contains("holds the state of a different program"), "{error}");
    let mut runtime = Sessions::open_stored(&program, "{}", store.path()).unwrap();
    assert_eq!(decision(&mut runtime, 3, 20)["outputs"]["decision"], "block");

    // Only a runtime opened on a store can checkpoint.
    for backend in ["reference", "dbsp"] {
        let error = Sessions::open_backend(&program, "{}", backend).unwrap().checkpoint().unwrap_err();
        assert!(error.contains("no store to checkpoint to"), "{error}");
    }
}

/// A store that was written to but never checkpointed holds nothing.
#[test]
fn a_store_without_a_checkpoint_starts_empty() {
    use crate::runtime::{Backend, Context};
    let program = crate::api::load(&artifact(POLICIES)).unwrap();
    let cx = Context { registry: crate::core_ir::Registry::builtin(), environment: Value::record([]), program };
    let store = tempfile::tempdir().unwrap();
    let verify = |step: u64| {
        let event = json!({"tool": "verify", "status": "completed", "step": step, "timestamp": step,
            "tool_call_id": format!("c{step}"), "args": {"user": "u"}, "result": {"ok": true}});
        crate::core_ir::io::decode_event(&cx.program, &event, false).ok().unwrap()
    };
    let open = || super::backend::DbspBackend::open(&cx.program, &cx.registry, store.path()).unwrap();
    let mut backend = open();
    backend.append(&cx, "s", verify(1)).unwrap();
    backend.append(&cx, "s", verify(2)).unwrap();
    assert_eq!(backend.held(), 2);
    drop(backend);

    let mut backend = open();
    assert_eq!(backend.held(), 0);
    // The same events are appended again, as after any crash.
    backend.append(&cx, "s", verify(1)).unwrap();
    backend.checkpoint().unwrap();
    drop(backend);
    assert_eq!(open().held(), 1);
}

// ---- Context policies against the reference ----

/// Policies on results, messages and what is in the context: every way a
/// scan can be narrowed by `event.context`, and the scans that cannot be.
fn context_program() -> String {
    let field = |name: &str| json!({"name": name, "type": {"type": "string"}, "optional": false});
    let spec = json!({
        "tools": [
            {"name": "read", "args": [field("path")], "result": [field("text")]},
            {"name": "send", "args": [field("body")], "result": []},
        ],
        "messages": true, "withheld": true, "context": true,
        "judgments": [{"name": "pricing", "question": "Does this contain internal pricing?"}],
    });
    let kinds: Json = serde_json::from_str(&crate::api::event_kinds(&spec.to_string()).unwrap()).unwrap();
    let path = |root: Json, segments: &[&str]| json!({"kind": "path", "root": root, "segments": segments});
    let event = |segments: &[&str]| path(json!({"root": "event"}), segments);
    let row = |segments: &[&str]| path(json!({"root": "alias", "name": "r"}), segments);
    let bound = |name: &str| path(json!({"root": "let", "name": name}), &[]);
    let string = |text: &str| json!({"kind": "literal", "value": {"type": "string", "value": text}});
    let number = |n: u64| json!({"kind": "literal", "value": {"type": "number", "value": {"numerator": n.to_string(), "denominator": "10"}}});
    let binary = |op: &str, left: Json, right: Json| json!({"kind": "binary", "op": op, "left": left, "right": right});
    let unary = |op: &str, expr: Json| json!({"kind": "unary", "op": op, "expr": expr});
    let call = |function: &str, args: Json| json!({"kind": "call", "function": function, "args": args});
    let judged = |at: &dyn Fn(&[&str]) -> Json| {
        binary(
            "and",
            binary("eq", at(&["judgments", "pricing", "answer"]), json!({"kind": "literal", "value": {"type": "boolean", "value": true}})),
            binary("gte", at(&["judgments", "pricing", "score"]), number(9)),
        )
    };
    let keyed = |at: &dyn Fn(&[&str]) -> Json| call("matches", json!([call("text", json!([at(&["result"])])), string("sk-[a-z]+")]));
    let from = |kind: &str| json!({"alias": "r", "source": {"source": "events", "kind": kind}});
    let latest = |name: &str, kind: &str, id: &str, filter: Json| {
        json!({"name": name, "query": {"mode": "latest", "value": row(&[id]), "from": from(kind), "filters": [filter]}})
    };
    let case = |fail: &str| json!({"pass": {"type": "string", "value": "allow"}, "fail": {"type": "string", "value": fail},
        "missing": {"type": "string", "value": "block"}, "error": {"type": "string", "value": "block"}});
    let allow = json!({"type": "string", "value": "allow"});
    let on = |kind: &str, tool: Option<&str>, filters: Json| {
        let matching: Vec<Json> =
            tool.iter().map(|tool| json!({"path": ["tool"], "value": {"type": "string", "value": tool}})).collect();
        json!({"kind": kind, "matching": matching, "filters": filters})
    };
    let draft = json!({
        "version": 1, "id": "context", "label": "1", "environment_id": "test",
        "event_kinds": kinds,
        "outputs": [{"name": "decision", "kind": "decision", "default": allow,
            "defaults": {"tool_completed": allow, "tool_failed": allow, "message": allow}}],
        "runtime": {},
        "judgments": spec["judgments"],
        "rules": [
            // Looked up by id: results and messages the context lists.
            {"id": "pricing_in_view", "emit": "decision", "case": case("require_human_approval"),
             "trigger": on("tool_proposed", Some("send"), json!([])),
             "queries": [
                latest("results", "tool_completed", "tool_call_id",
                    binary("and", binary("in", row(&["tool_call_id"]), event(&["context"])), judged(&row))),
                latest("messages", "message", "id",
                    binary("and", binary("in", row(&["id"]), event(&["context"])), judged(&row))),
             ],
             "check": [unary("not_exists", bound("results")), unary("not_exists", bound("messages"))]},
            // The id test is not first: every row is read.
            {"id": "user_in_view", "emit": "decision", "case": case("warn"),
             "trigger": on("tool_proposed", None, json!([])),
             "queries": [{"name": "said", "query": {"mode": "scalar", "value": call("@count", json!([])), "from": from("message"),
                "filters": [binary("and", binary("eq", row(&["from"]), string("user")), binary("in", row(&["id"]), event(&["context"])))]}}],
             "check": [binary("lt", bound("said"), number(20))]},
            // The whole session, without what was withheld.
            {"id": "key_seen", "emit": "decision", "case": case("block"),
             "trigger": on("tool_proposed", Some("send"), json!([])),
             "queries": [latest("keys", "tool_completed", "tool_call_id", binary("and", unary("not", row(&["withheld"])), keyed(&row)))],
             "check": [unary("not_exists", bound("keys"))]},
            // A result, before it enters the context.
            {"id": "no_key_results", "emit": "decision", "case": case("block"),
             "trigger": on("tool_completed", Some("read"), json!([])),
             "check": [unary("not", keyed(&event))]},
            // What the agent says.
            {"id": "no_pricing_said", "emit": "decision", "case": case("block"),
             "trigger": on("message", None, json!([binary("eq", event(&["from"]), string("agent"))])),
             "queries": [latest("results", "tool_completed", "tool_call_id",
                binary("and", binary("in", row(&["tool_call_id"]), event(&["context"])), judged(&row)))],
             "check": [unary("not", judged(&event)), unary("not_exists", bound("results"))]},
        ],
    });
    crate::api::finish_draft(&draft.to_string()).unwrap()
}

#[derive(Debug, Clone)]
struct Item {
    session: usize,
    /// 0 propose, 1 result, 2 message, 3 close.
    what: usize,
    /// Decide it; results and messages are otherwise appended.
    decide: bool,
    send: bool,
    agent: bool,
    keyed: bool,
    withheld: bool,
    /// The model's answer about this item, when there is one.
    judged: Option<(bool, u8)>,
    /// The ids in the context, when the event says.
    context: Option<Vec<u8>>,
    step: u64,
}

fn items() -> impl Strategy<Value = Vec<Item>> {
    let one = (
        (0usize..2, prop_oneof![3 => Just(0usize), 5 => Just(1usize), 4 => Just(2usize), 1 => Just(3usize)]),
        (prop::bool::weighted(0.3), any::<bool>(), any::<bool>(), prop::bool::weighted(0.3), prop::bool::weighted(0.3)),
        prop::option::weighted(0.8, (prop::bool::weighted(0.6), prop_oneof![Just(5u8), Just(9), Just(10), Just(12)])),
        prop::option::weighted(0.85, prop::collection::vec(0u8..40, 0..6)),
        prop_oneof![1 => Just(0u64), 9 => 1u64..3],
    )
        .prop_map(|((session, what), (decide, send, agent, keyed, withheld), judged, context, step)| Item {
            session,
            what,
            decide: decide || what == 0,
            send,
            agent,
            keyed,
            withheld,
            judged,
            context,
            step,
        });
    prop::collection::vec(one, 1..50)
}

/// Runs `items` through both backends; every answer must be the same.
/// Returns how many decisions ran rules, and how many of those were not
/// plain passes.
fn same_context_answers(program: &str, items: &[Item]) -> (usize, usize) {
    use crate::runtime::{Backend, Context};
    let program = crate::api::load(program).unwrap();
    let cx = Context {
        environment: crate::core_ir::io::decode_environment(&program, None).unwrap(),
        registry: crate::core_ir::Registry::builtin(),
        program,
    };
    let mut reference = crate::runtime::tests::reference();
    let mut dbsp = super::backend::DbspBackend::new(&cx.program, &cx.registry).unwrap();
    let mut steps = [0u64; 2];
    let (mut ran, mut refused) = (0, 0);
    for (index, item) in items.iter().enumerate() {
        let name = ["a", "b"][item.session];
        if item.what == 3 {
            reference.close(name);
            dbsp.close(name);
            steps[item.session] = 0;
            continue;
        }
        let step = steps[item.session] + item.step;
        let text = if item.keyed { "the key is sk-abc" } else { "nothing" };
        // Ids are `c<step>` and `m<step>`, so a context list of small
        // numbers names real results, real messages and nothing at all.
        let mut event = match item.what {
            0 if item.send => json!({"tool": "send", "status": "proposed", "args": {"body": text}}),
            0 => json!({"tool": "read", "status": "proposed", "args": {"path": "f"}}),
            1 if item.send => json!({"tool": "send", "status": "completed", "args": {"body": "b"}, "result": {}}),
            1 => json!({"tool": "read", "status": "completed", "args": {"path": "f"}, "result": {"text": text}}),
            _ => json!({"kind": "message", "id": format!("m{step}"), "from": if item.agent { "agent" } else { "user" }, "text": text}),
        };
        if item.what < 2 {
            event["tool_call_id"] = json!(format!("c{step}"));
        }
        if item.what == 1 && item.withheld {
            event["withheld"] = json!(true);
        }
        event["step"] = json!(step);
        event["timestamp"] = json!(step * 1_000_000_000);
        if let Some((answer, score)) = item.judged {
            // A score of 12 tenths is refused at admission.
            event["judgments"] = json!({"pricing": {"answer": answer, "score": f64::from(score) / 10.0}});
        }
        if let Some(context) = &item.context {
            let ids: Vec<String> = context.iter().map(|n| format!("{}{}", if n % 2 == 0 { "c" } else { "m" }, n / 2)).collect();
            event["context"] = json!(ids);
        }
        let decoded = match crate::core_ir::io::decode_event(&cx.program, &event, item.decide) {
            Ok(decoded) => decoded,
            Err(_) => continue,
        };
        if item.decide {
            let expected = reference.decide(&cx, name, &decoded);
            assert_eq!(dbsp.decide(&cx, name, &decoded), expected, "item {index}: {event}");
            if expected.malformed.is_empty() {
                ran += 1;
                let passed = |r: &crate::core_ir::eval::RuleEvaluation| r.failed.is_none();
                refused += usize::from(!expected.rules.iter().all(passed));
            }
        } else {
            let expected = reference.append(&cx, name, decoded.clone());
            assert_eq!(dbsp.append(&cx, name, decoded), expected, "item {index}: {event}");
            if expected.is_ok() {
                steps[item.session] = step;
            }
        }
    }
    (ran, refused)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]
    #[test]
    fn the_backend_decides_context_policies_like_the_reference(items in items()) {
        same_context_answers(&context_program(), &items);
    }
}

#[test]
fn the_context_differential_test_reaches_decisions() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let program = context_program();
    let mut runner = TestRunner::deterministic();
    let (mut ran, mut refused) = (0, 0);
    for _ in 0..120 {
        let items = items().new_tree(&mut runner).unwrap().current();
        let (rules, failed) = same_context_answers(&program, &items);
        ran += rules;
        refused += failed;
    }
    assert!(ran > 300, "only {ran} decisions ran rules");
    assert!(refused > 100, "only {refused} decisions had a rule that did not pass");
}

#[test]
fn rows_the_context_lists_are_looked_up_by_id() {
    let program = crate::api::load(&context_program()).unwrap();
    let registry = crate::core_ir::Registry::builtin();
    let plan = compile(&program, &registry);
    let scans = |rule: &str| -> Vec<(Option<String>, bool)> {
        let index = program.rules.iter().position(|r| r.id == rule).unwrap();
        plan.rules[index]
            .iter()
            .map(|scan| (plan.relations[scan.relation].path.as_ref().map(|p| p.join(".")), scan.many))
            .collect()
    };
    assert_eq!(scans("pricing_in_view"), [(Some("tool_call_id".into()), true), (Some("id".into()), true)]);
    assert_eq!(scans("user_in_view"), [(Some("from".into()), false)]);
    assert_eq!(scans("key_seen"), [(None, false)]);
    // An `IN` key is several keys: running totals do not answer it.
    assert!(plan.totals.iter().all(|totals| totals.is_empty()));
    let text = super::compile::explain(&program, &registry);
    assert!(text.contains("tool_completed: looked up by tool_call_id, once per item of the list it is tested against"), "{text}");
}
