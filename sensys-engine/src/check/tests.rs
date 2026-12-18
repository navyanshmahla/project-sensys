use super::*;
use crate::frontend::LoweringContext;

fn ctx() -> LoweringContext {
    LoweringContext {
        policy_bundle_id: "check_test".into(),
        version: "0.1.0".into(),
        environment_id: "default".into(),
    }
}

const TOOLS: &str = r#"SENSYS 1
TOOL send_refund {
  ARGS { case_id: string customer_id: string amount: number divisor: number approval_id: string? }
  RESULT { refund_id: string }
}
TOOL lookup { ARGS { q: string } }
"#;

fn check(body: &str) -> CheckReport {
    let source = format!("{TOOLS}\n{body}");
    check_sensys_source(&source, ctx(), &CheckOptions::default()).expect("compiles")
}

fn kinds(report: &CheckReport) -> Vec<(FindingKind, Option<String>)> {
    report.findings.iter().map(|f| (f.kind, f.policy.clone())).collect()
}

fn answer(report: &CheckReport, q: Question, policy: Option<&str>) -> Answer {
    report
        .results
        .iter()
        .find(|r| r.question == q && r.policy.as_deref() == policy)
        .unwrap_or_else(|| panic!("no result for {q:?} {policy:?}"))
        .answer
}

#[test]
fn contradictory_requirements_are_never_allowed() {
    let r = check(
        r#"
POLICY bulk_only { WHEN send_refund.PROPOSED REQUIRE event.args.amount >= 1000 ON PASS ALLOW ON FAIL BLOCK }
POLICY small_only { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    assert_eq!(answer(&r, Question::CanAllow, None), Answer::No);
    assert!(kinds(&r).contains(&(FindingKind::NeverAllowed, None)));
    assert_eq!(r.unmatched_tools, vec!["lookup".to_string()]);
}

#[test]
fn compatible_requirements_have_an_allowed_example() {
    let r = check(
        r#"
POLICY bounded { WHEN send_refund.PROPOSED REQUIRE event.args.amount > 0 AND event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    let result = r.results.iter().find(|r| r.question == Question::CanAllow).unwrap();
    assert_eq!(result.answer, Answer::Yes);
    let example = result.example.as_ref().unwrap();
    assert!(example.confirmed);
    assert!(example.event["args"]["amount"].is_number() || example.event["args"]["amount"].is_string());
    assert!(r.findings.is_empty(), "{:?}", r.findings);
}

#[test]
fn unsatisfiable_trigger_is_dead() {
    let r = check(
        r#"
POLICY dead { WHEN send_refund.PROPOSED WHERE event.args.amount > 500 WHERE event.args.amount < 100
  REQUIRE event.args.amount > 0 ON PASS ALLOW ON FAIL BLOCK }
POLICY live { WHEN send_refund.PROPOSED REQUIRE event.args.amount > 0 ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    assert_eq!(answer(&r, Question::PolicyApplies, Some("dead")), Answer::No);
    assert!(kinds(&r).contains(&(FindingKind::DeadPolicy, Some("dead".into()))));
    assert_eq!(answer(&r, Question::PolicyApplies, Some("live")), Answer::Yes);
}

#[test]
fn tautology_never_fails() {
    let r = check(
        r#"
POLICY always { WHEN send_refund.PROPOSED REQUIRE event.args.amount > 0 OR event.args.amount <= 0 ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    assert!(kinds(&r).contains(&(FindingKind::NeverFails, Some("always".into()))));
}

#[test]
fn milder_overlapping_policy_is_shadowed() {
    let r = check(
        r#"
POLICY cap { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }
POLICY big_warn { WHEN send_refund.PROPOSED WHERE event.args.amount > 500
  REQUIRE event.args.amount < 100 ON PASS ALLOW ON FAIL WARN }
"#,
    );
    assert!(kinds(&r).contains(&(FindingKind::ShadowedPolicy, Some("big_warn".into()))));
    assert_eq!(answer(&r, Question::PolicyMatters, Some("cap")), Answer::Yes);
}

#[test]
fn optional_field_missing_routes_to_on_missing() {
    // Without approval_id the comparison is MISSING, mapped to BLOCK: a
    // proposal without it can never be allowed, but one with it can.
    let r = check(
        r#"
POLICY needs_approval { WHEN send_refund.PROPOSED REQUIRE event.args.approval_id == "a1"
  ON PASS ALLOW ON FAIL BLOCK ON MISSING BLOCK }
"#,
    );
    assert_eq!(answer(&r, Question::CanAllow, None), Answer::Yes);
    let example = &r.results.iter().find(|r| r.question == Question::CanAllow).unwrap().example;
    assert_eq!(example.as_ref().unwrap().event["args"]["approval_id"], "a1");
    assert_eq!(answer(&r, Question::PolicyCanFail, Some("needs_approval")), Answer::Yes);
}

#[test]
fn missing_beats_fail_only_when_evaluated() {
    // `approval_id EXISTS AND ...` short-circuits, so the policy never yields
    // MISSING; a policy that is allowed only on MISSING then is never allowed.
    let r = check(
        r#"
POLICY guarded { WHEN send_refund.PROPOSED
  REQUIRE event.args.approval_id EXISTS AND event.args.approval_id == "a1"
  ON PASS BLOCK ON FAIL BLOCK ON MISSING ALLOW ON ERROR BLOCK }
"#,
    );
    assert_eq!(answer(&r, Question::CanAllow, None), Answer::No);
}

#[test]
fn division_by_zero_is_an_error_outcome() {
    let r = check(
        r#"
POLICY ratio { WHEN send_refund.PROPOSED REQUIRE event.args.amount / event.args.divisor < 10
  ON PASS BLOCK ON FAIL BLOCK ON MISSING BLOCK ON ERROR ALLOW }
"#,
    );
    let result = r.results.iter().find(|r| r.question == Question::CanAllow).unwrap();
    assert_eq!(result.answer, Answer::Yes);
    assert_eq!(result.example.as_ref().unwrap().event["args"]["divisor"], 0);
}

#[test]
fn env_defaults_are_fixed_and_free_fields_are_not() {
    let fixed = check(
        r#"
ENV { limit: number = 100 }
POLICY cap { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= env.limit ON PASS ALLOW ON FAIL BLOCK }
POLICY big { WHEN send_refund.PROPOSED REQUIRE event.args.amount > 200 ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    assert_eq!(answer(&fixed, Question::CanAllow, None), Answer::No);
    let free = check(
        r#"
ENV { limit: number }
POLICY cap { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= env.limit ON PASS ALLOW ON FAIL BLOCK }
POLICY big { WHEN send_refund.PROPOSED REQUIRE event.args.amount > 200 ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    assert_eq!(answer(&free, Question::CanAllow, None), Answer::Yes);
}

#[test]
fn env_arrays_and_literal_arrays() {
    let r = check(
        r#"
ENV { blocked: array<string> }
POLICY not_blocked { WHEN send_refund.PROPOSED
  REQUIRE event.args.customer_id NOT IN env.blocked
  REQUIRE event.args.case_id IN ["c1", "c2"]
  ON PASS ALLOW ON FAIL BLOCK }
POLICY is_blocked { WHEN send_refund.PROPOSED
  REQUIRE event.args.customer_id IN env.blocked
  ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    // Both can pass separately, never together.
    assert_eq!(answer(&r, Question::CanAllow, None), Answer::No);
    assert_eq!(answer(&r, Question::PolicyCanFail, Some("not_blocked")), Answer::Yes);
}

#[test]
fn quantifiers_over_literal_arrays() {
    let r = check(
        r#"
POLICY q { WHEN send_refund.PROPOSED
  REQUIRE ALL(x IN [1, 2, 3], x < event.args.amount)
  REQUIRE ANY(x IN [10, 20], x > event.args.amount)
  ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    let result = r.results.iter().find(|r| r.question == Question::CanAllow).unwrap();
    assert_eq!(result.answer, Answer::Yes);
    let tight = check(
        r#"
POLICY q { WHEN send_refund.PROPOSED
  REQUIRE ALL(x IN [1, 2, 30], x < event.args.amount)
  REQUIRE ANY(x IN [10, 20], x > event.args.amount)
  ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    assert_eq!(answer(&tight, Question::CanAllow, None), Answer::No);
}

#[test]
fn unmatched_tool_default_decides_when_no_policy_applies() {
    // The only policy never applies to small refunds, so UNMATCHED_TOOL
    // (BLOCK by default) decides them; ALLOW then needs a big refund.
    let r = check(
        r#"
POLICY big { WHEN send_refund.PROPOSED WHERE event.args.amount > 500 REQUIRE event.args.amount < 600 ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    let result = r.results.iter().find(|r| r.question == Question::CanAllow).unwrap();
    assert_eq!(result.answer, Answer::Yes);
    let amount = &result.example.as_ref().unwrap().event["args"]["amount"];
    let amount = amount.as_i64().map(|a| a as f64).unwrap_or_else(|| {
        let (n, d) = amount.as_str().unwrap().split_once('/').unwrap();
        n.parse::<f64>().unwrap() / d.parse::<f64>().unwrap()
    });
    assert!(amount > 500.0 && amount < 600.0, "{amount}");
}

#[test]
fn examples_include_the_history_they_need() {
    let r = check(
        r#"
POLICY two_lookups_first {
  WHEN send_refund.PROPOSED
  LET looked = SELECT COUNT() FROM lookup.COMPLETED AS l WHERE l.args.q == event.args.case_id BEFORE event.step
  REQUIRE looked >= 2
  ON PASS ALLOW ON FAIL BLOCK
}
"#,
    );
    let result = r.results.iter().find(|r| r.question == Question::CanAllow).unwrap();
    assert_eq!(result.answer, Answer::Yes);
    let example = result.example.as_ref().unwrap();
    assert!(example.confirmed, "{:?}", result.approximated);
    let case = &example.event["args"]["case_id"];
    let matching = example.history.iter().filter(|h| h["tool"] == "lookup" && &h["args"]["q"] == case).count();
    assert!(matching >= 2, "{:#?}", example.history);
}

#[test]
fn binding_conflicts_are_unconfirmed_until_proven() {
    // Contradictory over history; the proof encoding cannot see it yet, but
    // no bounded example exists, so the `yes` stays unconfirmed.
    let r = check(
        r#"
POLICY needs_prior { WHEN send_refund.PROPOSED
  LET prior = SELECT LATEST s FROM send_refund.COMPLETED AS s WHERE s.args.case_id == event.args.case_id BEFORE event.step
  REQUIRE prior EXISTS ON PASS ALLOW ON FAIL BLOCK }
POLICY no_prior { WHEN send_refund.PROPOSED
  LET prior = SELECT LATEST s FROM send_refund.COMPLETED AS s WHERE s.args.case_id == event.args.case_id BEFORE event.step
  REQUIRE prior NOT EXISTS ON PASS ALLOW ON FAIL BLOCK }
"#,
    );
    let result = r.results.iter().find(|r| r.question == Question::CanAllow).unwrap();
    let example = result.example.as_ref().expect("approximate yes");
    assert!(!example.confirmed);
    assert!(result.approximated.iter().any(|a| a.starts_with("no example")), "{:?}", result.approximated);
}

// ---- replay oracle: bounded models re-evaluated by the reference ----

mod replay {
    use super::ctx;
    use crate::check::questions::{encode, Encoding};
    use crate::check::symbols::{ArrKind, Encoder, Node};
    use crate::check::val::{model_bool, model_int, Concrete};
    use crate::check::CheckOptions;
    use crate::frontend::compile_sensys_source;
    use crate::check::val::{int_lit, real_lit, string_lit, Vals};
    use crate::optimizer::reference::{evaluate_ir, Event, EventStatus, Exact, Input, Outcome, Value};
    use crate::policy_ir::{CompiledPolicyProgramIr, HistoricalStatusIr, PolicyRuleIr, ToolSchemaIr, TypeIr};
    use std::collections::BTreeMap;
    use z3::ast::{Bool, Datatype, Int};
    use z3::{Model, SatResult};

    /// A model's value of a tree; `None` for an absent (Missing) value.
    fn concrete(enc: &Encoder, model: &Model, node: &Node) -> Option<Value> {
        match node {
            Node::Leaf(v) => {
                assert!(!model_bool(model, &v.missing) && !model_bool(model, &v.error), "faulted input");
                match enc.vals.decode(model, &v.v) {
                    Concrete::Missing => None,
                    c => Some(c.to_value()),
                }
            }
            Node::Arr(a) => {
                if !model_bool(model, &a.present) {
                    return None;
                }
                let ArrKind::Items(items) = &a.kind else { panic!("opaque array in bounded mode") };
                Some(Value::Array(
                    items
                        .iter()
                        .filter(|i| model_bool(model, &i.active))
                        .map(|i| enc.vals.decode(model, &i.v.v).to_value())
                        .collect(),
                ))
            }
            Node::Rec { present, fields, .. } => {
                if !model_bool(model, present) {
                    return None;
                }
                Some(Value::Record(
                    fields
                        .iter()
                        .filter_map(|(k, n)| Some((k.clone(), concrete(enc, model, n)?)))
                        .collect(),
                ))
            }
        }
    }

    fn event(enc: &Encoder, model: &Model, tool: &str, status: EventStatus, node: &Node, step: &Int, time: &Int) -> Event {
        let Some(Value::Record(payload)) = concrete(enc, model, node) else { panic!("event is a record") };
        let Some(Value::String(tool_call_id)) = payload.get("tool_call_id").cloned() else {
            panic!("tool_call_id")
        };
        Event {
            tool: tool.into(),
            status,
            step: u64::try_from(model_int(model, step)).expect("step"),
            timestamp: model_int(model, time),
            tool_call_id,
            payload,
        }
    }

    fn input(enc: &Encoder, model: &Model, tool: &ToolSchemaIr, e: &Encoding) -> Input {
        let mut history = Vec::new();
        for (name, status, slots) in e.history.as_ref().expect("bounded").streams() {
            let status = match status {
                HistoricalStatusIr::Completed => EventStatus::Completed,
                HistoricalStatusIr::Failed => EventStatus::Failed,
            };
            for s in slots.iter().filter(|s| model_bool(model, &s.active)) {
                history.push(event(enc, model, &name, status, &s.row.node, &s.row.step, &s.row.time));
            }
        }
        history.sort_by_key(|e| e.step);
        Input {
            event: event(enc, model, &tool.name, EventStatus::Proposed, &e.event.node, &e.event.step, &e.event.time),
            history,
            environment: concrete(enc, model, &e.env).unwrap_or(Value::Record(BTreeMap::new())),
        }
    }

    fn outcome(n: BigInt) -> Outcome {
        match n.to_string().as_str() {
            "0" => Outcome::NotApplicable,
            "1" => Outcome::Pass,
            "2" => Outcome::Fail,
            "3" => Outcome::Missing,
            "4" => Outcome::Error,
            other => panic!("outcome {other}"),
        }
    }
    use num_bigint::BigInt;

    /// For every policy outcome and final decision the bounded encoding can
    /// reach, takes a model, rebuilds the concrete input and checks that the
    /// reference evaluator agrees. Returns the number of models replayed.
    fn replay(program: &CompiledPolicyProgramIr, rows: usize) -> usize {
        let enc = Encoder::new(program);
        let options = CheckOptions::default();
        let mut replayed = 0;
        for tool in &program.tool_registry {
            let policies: Vec<&PolicyRuleIr> =
                program.bundle.policies.iter().filter(|p| p.trigger.tool == tool.name).collect();
            if policies.is_empty() {
                continue;
            }
            let e = encode(&enc, tool, &policies, Some(rows));
            assert!(e.approximated(None).is_empty(), "bounded encoding approximated: {:?}", e.approximated(None));
            let solver = e.solver(&options);
            let mut goals: Vec<Bool> = Vec::new();
            for p in &e.policies {
                goals.extend((0..=4).map(|o| p.outcome.eq(Int::from_i64(o))));
            }
            goals.extend((0..=3).map(|d| e.final_.eq(Int::from_i64(d))));
            for goal in goals {
                solver.push();
                solver.assert(&goal);
                if solver.check() == SatResult::Sat {
                    let model = solver.get_model().expect("model");
                    agree(&enc, program, tool, &policies, &e, &model);
                    replayed += 1;
                }
                solver.pop(1).expect("pop");
            }
        }
        replayed
    }

    /// The reference evaluator, run on the model's input, gives the model's
    /// per-policy outcomes and final decision.
    fn agree(
        enc: &Encoder,
        program: &CompiledPolicyProgramIr,
        tool: &ToolSchemaIr,
        policies: &[&PolicyRuleIr],
        e: &Encoding,
        model: &Model,
    ) {
        let input = input(enc, model, tool, e);
        let eval = evaluate_ir(program, &input);
        for (p, s) in policies.iter().zip(&e.policies) {
            let got = eval.policies.iter().find(|r| r.policy_id == p.policy_id).unwrap();
            assert_eq!(
                got.outcome,
                outcome(model_int(model, &s.outcome)),
                "policy {} on {input:#?}\n{got:#?}",
                p.policy_id
            );
        }
        assert_eq!(
            BigInt::from(crate::check::policy::severity(eval.decision)),
            model_int(model, &e.final_),
            "final decision on {input:#?}"
        );
    }

    // ---- random concrete inputs, pinned into the bounded encoding ----

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
        fn pick<T: Clone>(&mut self, xs: &[T]) -> T {
            xs[self.below(xs.len() as u64) as usize].clone()
        }
    }

    const MINUTE: i64 = 60_000_000_000;

    /// Small domains, so equalities and boundaries are hit often.
    fn gen(rng: &mut Rng, ty: &TypeIr) -> Option<Value> {
        Some(match ty {
            TypeIr::String => Value::String(rng.pick(&["a", "b", "vip", "compliance_agent"]).into()),
            TypeIr::Number => Value::Number(Exact::integer(rng.pick(&[-1i64, 0, 1, 2, 10, 50, 100, 101, 600]))),
            TypeIr::Boolean => Value::Boolean(rng.below(2) == 0),
            TypeIr::Timestamp => Value::Timestamp(BigInt::from(rng.pick(&[0i64, 1, MINUTE]))),
            TypeIr::Duration => Value::Duration(BigInt::from(rng.pick(&[0i64, 1, MINUTE]))),
            TypeIr::Null => Value::Null,
            TypeIr::Any => match rng.below(4) {
                0 => Value::Null,
                1 => Value::Boolean(true),
                2 => Value::Number(Exact::integer(1)),
                _ => Value::String("a".into()),
            },
            TypeIr::Optional { inner } => {
                if rng.below(3) == 0 {
                    return None;
                }
                return gen(rng, inner);
            }
            TypeIr::Array { items } => {
                let n = rng.below(3);
                Value::Array((0..n).filter_map(|_| gen(rng, items)).collect())
            }
            TypeIr::Object { fields } => Value::Record(
                fields.iter().filter_map(|f| Some((f.name.clone(), gen(rng, &f.ty)?))).collect(),
            ),
        })
    }

    fn lit(vals: &Vals, v: &Value) -> Option<Datatype> {
        Some(match v {
            Value::Missing => vals.missing_v(),
            Value::Null => vals.null_v(),
            Value::Boolean(b) => vals.bool_v(&Bool::from_bool(*b)),
            Value::Number(e) => vals.num_v(&real_lit(&e.numerator().to_string(), &e.denominator().to_string())?),
            Value::String(s) => vals.str_v(&string_lit(s)),
            Value::Timestamp(t) => vals.ts_v(&int_lit(t)),
            Value::Duration(d) => vals.dur_v(&int_lit(d)),
            Value::Array(_) | Value::Record(_) => return None,
        })
    }

    /// Constraints fixing `node` to `v` (`None`: absent).
    fn pin(vals: &Vals, node: &Node, v: Option<&Value>, out: &mut Vec<Bool>) {
        match node {
            Node::Leaf(s) => {
                if let Some(d) = lit(vals, v.unwrap_or(&Value::Missing)) {
                    out.push(s.v.eq(&d));
                }
            }
            Node::Arr(a) => {
                out.push(a.present.eq(&Bool::from_bool(v.is_some())));
                let items = match v {
                    Some(Value::Array(items)) => items.as_slice(),
                    _ => &[],
                };
                if let ArrKind::Items(slots) = &a.kind {
                    for (i, slot) in slots.iter().enumerate() {
                        out.push(slot.active.eq(&Bool::from_bool(i < items.len())));
                        if let Some(x) = items.get(i).and_then(|x| lit(vals, x)) {
                            out.push(slot.v.v.eq(&x));
                        }
                    }
                }
            }
            Node::Rec { present, fields, .. } => {
                out.push(present.eq(&Bool::from_bool(v.is_some())));
                for (k, child) in fields {
                    let x = match v {
                        Some(Value::Record(m)) => m.get(k),
                        _ => None,
                    };
                    pin(vals, child, x, out);
                }
            }
        }
    }

    fn payload(rng: &mut Rng, tool: &ToolSchemaIr, status: EventStatus) -> BTreeMap<String, Value> {
        let mut p = BTreeMap::new();
        p.insert("args".into(), gen(rng, &TypeIr::Object { fields: tool.args.clone() }).unwrap());
        match status {
            EventStatus::Completed => {
                p.insert("result".into(), gen(rng, &TypeIr::Object { fields: tool.result.clone() }).unwrap());
            }
            EventStatus::Failed => {
                if let Some(e) = gen(rng, &TypeIr::Optional { inner: Box::new(TypeIr::Any) }) {
                    p.insert("error".into(), e);
                }
            }
            EventStatus::Proposed => {}
        }
        let agent = rng.pick(&["support_agent", "compliance_agent"]);
        p.insert(
            "metadata".into(),
            Value::record([("agent_id", Value::String(agent.into())), ("run_id", Value::String("r".into()))]),
        );
        p
    }

    /// Pins the bounded encoding to `cases` random inputs and replays each
    /// model. Every pinned input must be satisfiable.
    fn differential(program: &CompiledPolicyProgramIr, rows: usize, cases: u64) {
        let enc = Encoder::new(program);
        let options = CheckOptions::default();
        for tool in &program.tool_registry {
            let policies: Vec<&PolicyRuleIr> =
                program.bundle.policies.iter().filter(|p| p.trigger.tool == tool.name).collect();
            if policies.is_empty() {
                continue;
            }
            let e = encode(&enc, tool, &policies, Some(rows));
            assert!(e.approximated(None).is_empty(), "bounded encoding approximated: {:?}", e.approximated(None));
            let solver = e.solver(&options);
            let streams = e.history.as_ref().unwrap().streams();
            for seed in 1..=cases {
                let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
                let mut pins = Vec::new();
                let step = 2 + rng.below(8);
                let now = BigInt::from(1000 * 24 * 60 * MINUTE);
                let mut free: Vec<u64> = (0..step).collect();
                for (name, status, slots) in &streams {
                    let schema = program.tool_registry.iter().find(|t| &t.name == name).unwrap();
                    let status = match status {
                        HistoricalStatusIr::Completed => EventStatus::Completed,
                        HistoricalStatusIr::Failed => EventStatus::Failed,
                    };
                    let n = (rng.below(slots.len() as u64 + 1) as usize).min(free.len());
                    let mut steps: Vec<u64> =
                        (0..n).map(|_| free.remove(rng.below(free.len() as u64) as usize)).collect();
                    steps.sort();
                    for (i, slot) in slots.iter().enumerate() {
                        pins.push(slot.active.eq(&Bool::from_bool(i < n)));
                        let Some(&row_step) = steps.get(i) else { continue };
                        let offset = rng.pick(&[
                            -24 * 60 * MINUTE - 1, -24 * 60 * MINUTE, -24 * 60 * MINUTE + 1,
                            -15 * MINUTE - 1, -15 * MINUTE, -15 * MINUTE + 1,
                            -MINUTE - 1, -MINUTE, -MINUTE + 1, -1, 0, 1,
                        ]);
                        let row = Event {
                            tool: name.clone(),
                            status,
                            step: row_step,
                            timestamp: &now + offset,
                            tool_call_id: rng.pick(&["c1", "c2"]).into(),
                            payload: payload(&mut rng, schema, status),
                        };
                        pin(&enc.vals, &slot.row.node, Some(&row.value()), &mut pins);
                    }
                }
                let proposed = Event {
                    tool: tool.name.clone(),
                    status: EventStatus::Proposed,
                    step,
                    timestamp: now.clone(),
                    tool_call_id: "now".into(),
                    payload: payload(&mut rng, tool, EventStatus::Proposed),
                };
                pin(&enc.vals, &e.event.node, Some(&proposed.value()), &mut pins);
                if let (Some(schema), Node::Rec { fields, .. }) = (&program.environment, &e.env) {
                    for f in schema.fields.iter().filter(|f| f.default.is_none()) {
                        pin(&enc.vals, &fields[&f.name], gen(&mut rng, &f.ty).as_ref(), &mut pins);
                    }
                }
                solver.push();
                for p in &pins {
                    solver.assert(p);
                }
                assert_eq!(solver.check(), SatResult::Sat, "seed {seed}: pinned input rejected");
                let model = solver.get_model().expect("model");
                agree(&enc, program, tool, &policies, &e, &model);
                solver.pop(1).expect("pop");
            }
        }
    }

    fn program(source: &str) -> CompiledPolicyProgramIr {
        compile_sensys_source(source, ctx()).expect("compiles")
    }

    const REFUNDS: &str = r#"SENSYS 1
TOOL verify_refund_candidate {
  ARGS { case_id: string customer_id: string }
  RESULT { eligible: boolean verification_id: string }
}
TOOL approve_refund {
  ARGS { case_id: string }
  RESULT { approved: boolean approval_id: string }
}
TOOL send_refund {
  ARGS { case_id: string customer_id: string amount: number verification_id: string approval_id: string? }
  RESULT { refund_id: string }
}
ENV {
  daily_refund_limit: number = 1000
  blocked_customers: array<string>
}
AGENTS { support_agent compliance_agent }
RUNTIME { UNMATCHED_TOOL: ALLOW }

POLICY refund_requires_verification {
  WHEN send_refund.PROPOSED
  LET verification = SELECT LATEST v
    FROM verify_refund_candidate.COMPLETED AS v
    WHERE v.args.case_id == event.args.case_id
    WHERE v.args.customer_id == event.args.customer_id
    BEFORE event.step
  REQUIRE verification EXISTS
  REQUIRE verification.result.eligible
  REQUIRE verification.result.verification_id == event.args.verification_id
  ON PASS ALLOW ON FAIL BLOCK
}
POLICY high_value_refund_requires_compliance {
  WHEN send_refund.PROPOSED WHERE event.args.amount > 500
  LET approval = SELECT LATEST a
    FROM approve_refund.COMPLETED AS a
    WHERE a.metadata.agent_id == "compliance_agent"
    WHERE a.args.case_id == event.args.case_id
    WHERE a.result.approved
    BEFORE event.step
  REQUIRE approval EXISTS
  REQUIRE approval.result.approval_id == event.args.approval_id
  ON PASS ALLOW ON FAIL REQUIRE_HUMAN_APPROVAL ON MISSING REQUIRE_HUMAN_APPROVAL
}
POLICY prevent_duplicate_refund {
  WHEN send_refund.PROPOSED
  LET previous = SELECT FIRST r
    FROM send_refund.COMPLETED AS r
    WHERE r.args.case_id == event.args.case_id
    BEFORE event.step
  REQUIRE previous NOT EXISTS
  ON PASS ALLOW ON FAIL BLOCK
}
POLICY daily_refund_cap {
  WHEN send_refund.PROPOSED
  LET refunded_today = SELECT SUM(r.args.amount)
    FROM send_refund.COMPLETED AS r
    WHERE r.args.customer_id == event.args.customer_id
    WITHIN 24h
  REQUIRE refunded_today + event.args.amount <= env.daily_refund_limit
  ON PASS ALLOW ON FAIL BLOCK
}
POLICY refund_rate_and_failure_breaker {
  WHEN send_refund.PROPOSED
  LET recent = SELECT COUNT() FROM send_refund.COMPLETED AS r WITHIN 1m
  LET failures = SELECT COUNT()
    FROM send_refund.FAILED AS f
    WHERE f.args.customer_id == event.args.customer_id
    WITHIN 8 STEPS
  REQUIRE recent < 20
  REQUIRE failures < 3
  REQUIRE event.args.customer_id NOT IN env.blocked_customers
  ON PASS ALLOW ON FAIL BLOCK
}
POLICY refund_cooldown {
  WHEN send_refund.PROPOSED
  LET last = SELECT LATEST r
    FROM send_refund.COMPLETED AS r
    WHERE r.args.customer_id == event.args.customer_id
    BEFORE event.step
  REQUIRE last NOT EXISTS OR event.metadata.timestamp - last.metadata.timestamp >= 15m
  ON PASS ALLOW ON FAIL WARN
}
"#;

    #[test]
    fn refund_examples_replay() {
        let n = replay(&program(REFUNDS), 3);
        assert!(n >= 15, "only {n} models replayed");
        differential(&program(REFUNDS), 3, 300);
    }

    #[test]
    fn aggregates_faults_and_selection_replay() {
        let source = r#"SENSYS 1
TOOL pay {
  ARGS { account: string amount: number note: string? tags: array<string> }
  RESULT { fee: number? }
}
ENV { cap: number = 100 }
RUNTIME { UNMATCHED_TOOL: BLOCK }

POLICY min_max {
  WHEN pay.PROPOSED
  LET lo = SELECT MIN(p.args.amount) FROM pay.COMPLETED AS p WHERE p.args.account == event.args.account
  LET hi = SELECT MAX(p.args.amount) FROM pay.COMPLETED AS p WITHIN 3 STEPS
  REQUIRE lo NOT EXISTS OR event.args.amount >= lo
  REQUIRE hi NOT EXISTS OR hi <= env.cap
  ON PASS ALLOW ON FAIL WARN ON MISSING REQUIRE_HUMAN_APPROVAL ON ERROR BLOCK
}
POLICY optional_result_sum {
  WHEN pay.PROPOSED
  LET fees = SELECT SUM(p.result.fee) FROM pay.COMPLETED AS p BEFORE event.step
  REQUIRE fees < 10
  ON PASS ALLOW ON FAIL WARN ON MISSING REQUIRE_HUMAN_APPROVAL ON ERROR BLOCK
}
POLICY first_note {
  WHEN pay.PROPOSED WHERE "vip" IN event.args.tags
  LET first = SELECT FIRST p.args.note FROM pay.COMPLETED AS p WHERE p.args.amount > 0
  REQUIRE first == event.args.note
  ON PASS ALLOW ON FAIL WARN ON MISSING REQUIRE_HUMAN_APPROVAL ON ERROR BLOCK
}
POLICY faulting_filter {
  WHEN pay.PROPOSED
  LET big = SELECT COUNT() FROM pay.COMPLETED AS p WHERE p.args.amount > 50 WHERE p.result.fee > 1
  REQUIRE big < 2
  ON PASS ALLOW ON FAIL WARN ON MISSING REQUIRE_HUMAN_APPROVAL ON ERROR BLOCK
}
POLICY quarter_hour {
  WHEN pay.PROPOSED
  LET recent = SELECT COUNT() FROM pay.COMPLETED AS p WITHIN 15m
  REQUIRE recent < 1
  ON PASS ALLOW ON FAIL WARN
}
POLICY failures_divide {
  WHEN pay.PROPOSED
  LET failed = SELECT COUNT() FROM pay.FAILED AS f
  REQUIRE event.args.amount / failed < 50
  ON PASS ALLOW ON FAIL WARN ON MISSING REQUIRE_HUMAN_APPROVAL ON ERROR BLOCK
}
"#;
        let n = replay(&program(source), 3);
        assert!(n >= 15, "only {n} models replayed");
        differential(&program(source), 3, 300);
    }
}
