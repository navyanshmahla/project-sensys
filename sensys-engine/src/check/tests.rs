use super::atoms::Builder;
use super::formula::{Dnf, Lit, Model, Var, Vars};
use super::domain::Witness;
use super::questions::outcomes;
use super::*;
use crate::frontend::{compile_sensys_source, LoweringContext};
use crate::optimizer::reference::{evaluate_ir, Event, EventStatus, Exact, Input, Outcome, Value};
use crate::policy_ir::{
    CompiledPolicyProgramIr, ExprIr, FieldSchemaIr, LiteralIr, PolicyRuleIr, TypeIr,
};
use std::collections::BTreeMap;

fn ctx() -> LoweringContext {
    LoweringContext {
        policy_bundle_id: "check_test".into(),
        version: "0.1.0".into(),
        environment_id: "default".into(),
    }
}

const DECLS: &str = r#"SENSYS 1
TOOL send_refund {
  ARGS {
    case_id: string amount: number note: string? currency: string urgent: boolean
    delay: duration? customer: object { tier: string score: number } tags: array<string> extra: any
  }
}
TOOL lookup { ARGS { q: string } RESULT { hits: number } }
ENV { limit: number = 1000 region: string mode: string? }
"#;

fn program(policies: &str) -> (String, CompiledPolicyProgramIr) {
    let source = format!("{DECLS}{policies}");
    let program = compile_sensys_source(&source, ctx()).unwrap_or_else(|e| panic!("{e}\n{source}"));
    (source, program)
}

fn check(policies: &str) -> CheckReport {
    let (source, program) = program(policies);
    check_compiled(&program, &source)
}

fn kinds(r: &CheckReport) -> Vec<(FindingKind, Vec<String>)> {
    r.findings.iter().map(|f| (f.kind, f.policies.clone())).collect()
}

fn only(r: &CheckReport, kind: FindingKind, policies: &[&str]) {
    let want = vec![(kind, policies.iter().map(|p| p.to_string()).collect::<Vec<_>>())];
    assert_eq!(kinds(r), want, "{}", r.render_text());
}

fn quiet(r: &CheckReport) {
    assert!(r.findings.is_empty(), "{}", r.render_text());
}

// ---- One positive and one negative case per warning. ----

#[test]
fn never_passes() {
    let r = check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  REQUIRE event.args.amount >= 1000
  REQUIRE event.args.amount <= 500
  ON PASS ALLOW ON FAIL BLOCK }"#,
    );
    only(&r, FindingKind::NeverPasses, &["p"]);
    let text = r.render_text();
    assert!(text.contains("REQUIRE event.args.amount >= 1000"), "{text}");
    assert!(text.contains("--> 11:11 p: REQUIRE"), "{text}");
    quiet(&check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  REQUIRE event.args.amount >= 500 AND event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
}

#[test]
fn dead_policy() {
    let r = check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  WHERE event.args.currency == "USD" WHERE event.args.currency IN ["EUR", "GBP"]
  REQUIRE event.args.urgent ON PASS ALLOW ON FAIL BLOCK }"#,
    );
    only(&r, FindingKind::DeadPolicy, &["p"]);
    quiet(&check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  WHERE event.args.currency == "USD" WHERE event.args.currency NOT IN ["EUR", "GBP"]
  REQUIRE event.args.urgent ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
}

#[test]
fn never_fails() {
    only(
        &check(
            r#"POLICY p { WHEN send_refund.PROPOSED WHERE event.args.amount > 100
  REQUIRE event.args.amount > 50 ON PASS ALLOW ON FAIL BLOCK }"#,
        ),
        FindingKind::NeverFails,
        &["p"],
    );
    // A tautology over a required field never fails ...
    only(
        &check(
            r#"POLICY p { WHEN send_refund.PROPOSED
  REQUIRE event.args.currency == "x" OR event.args.currency != "x" ON PASS ALLOW ON FAIL BLOCK }"#,
        ),
        FindingKind::NeverFails,
        &["p"],
    );
    // ... but over an optional one it can be MISSING.
    quiet(&check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  REQUIRE event.args.note == "x" OR event.args.note != "x" ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
    // Policies without requirements are filters on purpose.
    quiet(&check(
        r#"POLICY p { WHEN send_refund.PROPOSED WHERE event.args.amount > 100 ON PASS BLOCK ON FAIL BLOCK }"#,
    ));
}

#[test]
fn outcome_ignored() {
    let r = check(r#"POLICY p { WHEN send_refund.PROPOSED REQUIRE event.args.urgent ON PASS BLOCK ON FAIL BLOCK }"#);
    only(&r, FindingKind::OutcomeIgnored, &["p"]);
    let texts: Vec<&str> = r.findings[0].sources.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, ["ON PASS BLOCK", "ON FAIL BLOCK"]);
    quiet(&check(r#"POLICY p { WHEN send_refund.PROPOSED REQUIRE event.args.urgent ON PASS WARN ON FAIL BLOCK }"#));
}

#[test]
fn conflicting_policies() {
    let r = check(
        r#"POLICY bulk_only { WHEN send_refund.PROPOSED REQUIRE event.args.amount >= 1000 ON PASS ALLOW ON FAIL BLOCK }
POLICY small_only { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }"#,
    );
    only(&r, FindingKind::ConflictingPolicies, &["bulk_only", "small_only"]);
    assert_eq!(r.findings[0].sources.len(), 2);
    // Never both apply: no conflict.
    quiet(&check(
        r#"POLICY usd { WHEN send_refund.PROPOSED WHERE event.args.currency == "USD"
  REQUIRE event.args.amount >= 1000 ON PASS ALLOW ON FAIL BLOCK }
POLICY eur { WHEN send_refund.PROPOSED WHERE event.args.currency == "EUR"
  REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
    // Different tools never conflict.
    quiet(&check(
        r#"POLICY a { WHEN send_refund.PROPOSED REQUIRE event.args.case_id == "x" ON PASS ALLOW ON FAIL BLOCK }
POLICY b { WHEN lookup.PROPOSED REQUIRE event.args.q != "x" ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
}

#[test]
fn duplicate_policy() {
    let r = check(
        r#"POLICY a { WHEN send_refund.PROPOSED REQUIRE event.args.urgent ON PASS ALLOW ON FAIL BLOCK }
POLICY b { WHEN send_refund.PROPOSED REQUIRE event.args.urgent ON PASS ALLOW ON FAIL BLOCK }"#,
    );
    only(&r, FindingKind::DuplicatePolicy, &["b", "a"]);
    quiet(&check(
        r#"POLICY a { WHEN send_refund.PROPOSED REQUIRE event.args.urgent ON PASS ALLOW ON FAIL BLOCK }
POLICY b { WHEN send_refund.PROPOSED REQUIRE event.args.amount > 0 ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
    // Same requirement, milder effects: not a duplicate, but covered.
    only(
        &check(
            r#"POLICY a { WHEN send_refund.PROPOSED REQUIRE event.args.urgent ON PASS ALLOW ON FAIL BLOCK }
POLICY b { WHEN send_refund.PROPOSED REQUIRE event.args.urgent ON PASS ALLOW ON FAIL WARN }"#,
        ),
        FindingKind::CoveredPolicy,
        &["b", "a"],
    );
}

const DEMO: &str = r#"POLICY cap_small_refunds { WHEN send_refund.PROPOSED
  REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }
POLICY review_huge_refunds { WHEN send_refund.PROPOSED WHERE event.args.amount > 10000
  REQUIRE event.args.amount > 100
  ON PASS REQUIRE_HUMAN_APPROVAL ON FAIL REQUIRE_HUMAN_APPROVAL }
POLICY large_refunds_only { WHEN send_refund.PROPOSED REQUIRE event.args.amount >= 1000 ON PASS ALLOW ON FAIL BLOCK }"#;

#[test]
fn covered_policy_heads_its_consequences() {
    let r = check(DEMO);
    let shape: Vec<(FindingKind, bool, usize)> = r.findings.iter().map(|f| (f.kind, f.primary, f.group)).collect();
    assert_eq!(
        shape,
        [
            // review_huge_refunds: the headline, then its notes.
            (FindingKind::CoveredPolicy, true, 0),
            (FindingKind::ConflictingPolicies, false, 0),
            (FindingKind::NeverFails, false, 0),
            (FindingKind::OutcomeIgnored, false, 0),
            // A real contradiction, its own problem.
            (FindingKind::ConflictingPolicies, true, 4),
        ],
        "{}",
        r.render_text()
    );
    assert_eq!(r.findings[0].policies, ["review_huge_refunds", "cap_small_refunds"]);
    assert!(r.findings[0].message.contains("already decides BLOCK"), "{}", r.findings[0].message);
    assert_eq!(r.findings[1].because, [0]);
    assert_eq!(r.findings[4].policies, ["cap_small_refunds", "large_refunds_only"]);
    assert_eq!(r.problems(), 2);
    let text = r.render_text();
    assert!(text.contains("\n  note[never-fails]: `review_huge_refunds`"), "{text}");
    assert!(text.ends_with("2 problems (5 findings)\n"), "{text}");
}

#[test]
fn covered_policy() {
    // Equivalent policies cover each other: only the later is reported.
    only(
        &check(
            r#"POLICY a { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }
POLICY b { WHEN send_refund.PROPOSED REQUIRE NOT (event.args.amount > 500) ON PASS ALLOW ON FAIL BLOCK }"#,
        ),
        FindingKind::CoveredPolicy,
        &["b", "a"],
    );
    // A policy that can be less severe than `b` where `b` applies covers nothing.
    quiet(&check(
        r#"POLICY a { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL WARN }
POLICY b { WHEN send_refund.PROPOSED WHERE event.args.amount > 400 ON PASS REQUIRE_HUMAN_APPROVAL ON FAIL BLOCK }"#,
    ));
    // History-dependent policies are opaque and never cover anything.
    quiet(&check(
        r#"POLICY a { WHEN send_refund.PROPOSED
  LET n = SELECT COUNT() FROM lookup.COMPLETED AS q
  REQUIRE n > 0 ON PASS ALLOW ON FAIL BLOCK }
POLICY b { WHEN send_refund.PROPOSED WHERE event.args.urgent ON PASS WARN ON FAIL WARN }"#,
    ));
}

// ---- Language warnings. ----

fn check_with(decls: &str, policies: &str) -> CheckReport {
    let source = format!("{decls}{policies}");
    let program = compile_sensys_source(&source, ctx()).unwrap_or_else(|e| panic!("{e}\n{source}"));
    check_compiled(&program, &source)
}

#[test]
fn unused_binding() {
    let r = check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  LET n = SELECT COUNT() FROM lookup.COMPLETED AS q
  REQUIRE event.args.amount > 5 ON PASS ALLOW ON FAIL BLOCK }"#,
    );
    only(&r, FindingKind::UnusedBinding, &["p"]);
    assert_eq!(r.findings[0].sources[0].text, "LET n = SELECT COUNT() FROM lookup.COMPLETED AS q");
    // Read by a requirement, by another binding's source, or in a query.
    quiet(&check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  LET rows = SELECT ALL q FROM lookup.COMPLETED AS q
  LET last = SELECT FIRST r FROM rows AS r
  LET cut = SELECT COUNT() FROM lookup.COMPLETED AS q
  LET n = SELECT COUNT() FROM lookup.COMPLETED AS q WHERE q.result.hits > cut
  REQUIRE last EXISTS REQUIRE n > 0 ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
}

#[test]
fn unknown_agent() {
    let decls = "SENSYS 1\nTOOL pay { ARGS { amount: number } }\nAGENTS { support_bot billing_bot }\n";
    let r = check_with(
        decls,
        r#"POLICY p { WHEN pay.PROPOSED WHERE event.metadata.agent_id == "suport_bot"
  REQUIRE event.args.amount > 0 ON PASS ALLOW ON FAIL BLOCK }
POLICY q { WHEN pay.PROPOSED REQUIRE event.metadata.agent_id IN ["billing_bot", "ops"] ON PASS ALLOW ON FAIL BLOCK }"#,
    );
    // `p` and `q` also conflict (no agent is in both); only agents matter here.
    let got: Vec<(FindingKind, &str)> = r
        .findings
        .iter()
        .filter(|f| f.kind == FindingKind::UnknownAgent)
        .map(|f| (f.kind, f.message.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            (FindingKind::UnknownAgent, r#"`p` compares agent_id with "suport_bot", which is not in AGENTS; did you mean "support_bot"?"#),
            (FindingKind::UnknownAgent, r#"`q` compares agent_id with "ops", which is not in AGENTS; AGENTS lists support_bot, billing_bot"#),
        ],
        "{}",
        r.render_text()
    );
    // Known IDs, and programs without AGENTS, are fine.
    quiet(&check_with(
        decls,
        r#"POLICY p { WHEN pay.PROPOSED REQUIRE event.metadata.agent_id != "billing_bot" ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
    quiet(&check(r#"POLICY p { WHEN send_refund.PROPOSED REQUIRE event.metadata.agent_id == "anyone" ON PASS ALLOW ON FAIL BLOCK }"#));
}

#[test]
fn unguarded_tool() {
    let decls = |runtime: &str| {
        format!("SENSYS 1\nTOOL pay {{ ARGS {{ amount: number }} }}\nTOOL lookup {{ ARGS {{ q: string }} }}\nTOOL wipe {{ }}\n{runtime}")
    };
    let policy = r#"POLICY p { WHEN pay.PROPOSED LET n = SELECT COUNT() FROM lookup.COMPLETED AS l
  REQUIRE n > 0 ON PASS ALLOW ON FAIL BLOCK }"#;
    // `lookup` is read as history, so leaving it to UNMATCHED_TOOL is deliberate.
    let r = check_with(&decls("RUNTIME { UNMATCHED_TOOL: ALLOW }\n"), policy);
    only(&r, FindingKind::UnguardedTool, &[]);
    assert_eq!(r.findings[0].tool, "wipe");
    assert!(r.render_text().contains("--> 4:1 TOOL wipe { }"), "{}", r.render_text());
    quiet(&check_with(&decls(""), policy));
}

// ---- Silence when unsure. ----

#[test]
fn bindings_are_opaque() {
    // The counterexample to the Z3 proof mode: with fewer than three
    // completed payments `n` is absent, `n.c EXISTS` is FALSE, and the tool
    // is allowed. Nothing may claim otherwise.
    quiet(&check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  LET n = SELECT { c: COUNT() } FROM lookup.COMPLETED AS q HAVING COUNT() > 2
  REQUIRE n.c EXISTS
  ON PASS BLOCK ON FAIL ALLOW ON MISSING BLOCK ON ERROR BLOCK }"#,
    ));
    // A contradiction that needs history to see is out of scope.
    quiet(&check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  LET n = SELECT COUNT() FROM lookup.COMPLETED AS q
  REQUIRE n >= 2 REQUIRE n < 1 ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
}

#[test]
fn environment_defaults_are_not_assumed() {
    // The deployment may override `limit`; its default does not decide.
    quiet(&check(r#"POLICY p { WHEN send_refund.PROPOSED REQUIRE env.limit != 1000 ON PASS ALLOW ON FAIL BLOCK }"#));
    only(
        &check(
            r#"POLICY p { WHEN send_refund.PROPOSED REQUIRE env.region == "eu" AND env.region == "us"
  ON PASS ALLOW ON FAIL BLOCK }"#,
        ),
        FindingKind::NeverPasses,
        &["p"],
    );
}

#[test]
fn unsupported_constructs_are_opaque() {
    quiet(&check(
        r#"POLICY p { WHEN send_refund.PROPOSED
  REQUIRE event.args.amount * 2 > 10 AND event.args.amount < 0
  REQUIRE ANY(t IN event.args.tags, t == "vip")
  REQUIRE event.args.extra == 1
  REQUIRE event.args.case_id > "m"
  REQUIRE event.args.currency == env.region
  ON PASS ALLOW ON FAIL BLOCK }"#,
    ));
}

#[test]
fn faults_and_types_follow_the_reference() {
    // A present string is never NULL ...
    only(
        &check(r#"POLICY p { WHEN send_refund.PROPOSED REQUIRE event.args.currency != NULL ON PASS ALLOW ON FAIL BLOCK }"#),
        FindingKind::NeverFails,
        &["p"],
    );
    // ... and an absent one is MISSING (a fault), not NULL.
    quiet(&check(r#"POLICY p { WHEN send_refund.PROPOSED REQUIRE event.args.note != NULL ON PASS ALLOW ON FAIL BLOCK }"#));
    only(
        &check(r#"POLICY p { WHEN send_refund.PROPOSED REQUIRE event.args.note == NULL ON PASS ALLOW ON FAIL BLOCK }"#),
        FindingKind::NeverPasses,
        &["p"],
    );
    // Nested required records are understood.
    only(
        &check(
            r#"POLICY p { WHEN send_refund.PROPOSED
  REQUIRE event.args.customer.score > 5 AND event.args.customer.score < 5 ON PASS ALLOW ON FAIL BLOCK }"#,
        ),
        FindingKind::NeverPasses,
        &["p"],
    );
    // Durations are integers: nothing lies strictly between 1ns and 2ns.
    only(
        &check(
            r#"POLICY p { WHEN send_refund.PROPOSED
  WHERE event.args.delay EXISTS
  REQUIRE event.args.delay > 1ns AND event.args.delay < 2ns ON PASS ALLOW ON FAIL BLOCK }"#,
        ),
        FindingKind::NeverPasses,
        &["p"],
    );
}

#[test]
fn oversized_formulas_become_opaque() {
    // Each quantifier is opaque, so the product of the groups has 2^10 cubes.
    let ors: Vec<String> = (0..10)
        .map(|i| format!("(ANY(t IN event.args.tags, t == \"a{i}\") OR ANY(t IN event.args.tags, t == \"b{i}\"))"))
        .collect();
    let (_, program) = program(&format!(
        "POLICY p {{ WHEN send_refund.PROPOSED REQUIRE {} ON PASS ALLOW ON FAIL BLOCK }}",
        ors.join(" AND ")
    ));
    let mut b = Builder::new(&program.tool_registry[0], program.environment.as_ref());
    let c = b.cases(&program.bundle.policies[0].requirements[0]);
    let opaque = |d: &Dnf| d.0.iter().flatten().any(|l| matches!(l, Lit::Opaque(..)));
    assert!(opaque(&c.t) || opaque(&c.f), "expected the formula to be capped: {} {} {:?}", c.t.0.len(), c.f.0.len(), program.bundle.policies[0].requirements[0]);
}

// ---- Oracle: every satisfiable outcome is reached by the reference. ----

/// A schema-valid value: absent optionals, empty strings, zeros.
fn default_value(ty: &TypeIr) -> Option<Value> {
    Some(match ty {
        TypeIr::String => Value::String(String::new()),
        TypeIr::Number => Value::number(0),
        TypeIr::Boolean => Value::Boolean(false),
        TypeIr::Timestamp => Value::Timestamp(0.into()),
        TypeIr::Duration => Value::Duration(0.into()),
        TypeIr::Null | TypeIr::Any => Value::Null,
        TypeIr::Optional { .. } => return None,
        TypeIr::Array { .. } => Value::Array(Vec::new()),
        TypeIr::Object { fields } => record(fields),
    })
}

fn record(fields: &[FieldSchemaIr]) -> Value {
    Value::Record(
        fields.iter().filter_map(|f| Some((f.name.clone(), default_value(&f.ty)?))).collect(),
    )
}

fn set_path(target: &mut Value, segments: &[String], w: &Witness) {
    let Value::Record(fields) = target else { panic!("record") };
    let (head, rest) = segments.split_first().unwrap();
    if rest.is_empty() {
        match w {
            Witness::Missing => {
                fields.remove(head);
            }
            Witness::Value(v) => {
                fields.insert(head.clone(), v.clone());
            }
        }
    } else {
        let child = fields.entry(head.clone()).or_insert_with(|| Value::Record(BTreeMap::new()));
        set_path(child, rest, w);
    }
}

/// The concrete input a model describes; unconstrained fields take defaults.
fn input(program: &CompiledPolicyProgramIr, tool: usize, vars: &Vars, values: &BTreeMap<Var, Witness>) -> Input {
    let schema = &program.tool_registry[tool];
    let mut event = Value::record([
        ("args", record(&schema.args)),
        ("metadata", Value::record([("agent_id", Value::String("agent".into())), ("run_id", Value::String("run".into()))])),
    ]);
    let mut env = record(program.environment.as_ref().map(|e| e.fields.as_slice()).unwrap_or(&[]));
    let mut tool_call_id = "call".to_string();
    for (v, w) in values {
        let key = &vars.list[*v].key;
        if key.env {
            set_path(&mut env, &key.segments, w);
        } else if key.segments == ["tool_call_id"] {
            let Witness::Value(Value::String(s)) = w else { panic!("tool_call_id") };
            tool_call_id = s.clone();
        } else {
            set_path(&mut event, &key.segments, w);
        }
    }
    let Value::Record(payload) = event else { unreachable!() };
    Input {
        event: Event {
            tool: schema.name.clone(),
            status: EventStatus::Proposed,
            step: 0,
            timestamp: 0.into(),
            tool_call_id,
            payload,
        },
        history: Vec::new(),
        environment: env,
    }
}

/// For each policy and outcome the checker calls reachable without opaque
/// parts, replays a model through `evaluate_ir`. Returns models replayed.
fn replay(program: &CompiledPolicyProgramIr) -> usize {
    let mut replayed = 0;
    for (t, tool) in program.tool_registry.iter().enumerate() {
        let mut b = Builder::new(tool, program.environment.as_ref());
        let policies: Vec<(usize, &PolicyRuleIr)> =
            program.bundle.policies.iter().enumerate().filter(|(_, p)| p.trigger.tool == tool.name).collect();
        for (index, p) in policies {
            let Some(o) = outcomes(&mut b, p) else { continue };
            for (dnf, want) in [
                (&o.not_applicable, Outcome::NotApplicable),
                (&o.pass, Outcome::Pass),
                (&o.fail, Outcome::Fail),
                (&o.missing, Outcome::Missing),
                (&o.error, Outcome::Error),
            ] {
                for cube in &dnf.0 {
                    if cube.iter().any(|l| matches!(l, Lit::Opaque(..))) {
                        continue;
                    }
                    let Model { values, .. } = super::formula::model(&b.vars, cube).expect("cubes are satisfiable");
                    let input = input(program, t, &b.vars, &values);
                    let got = evaluate_ir(program, &input).policies[index].outcome;
                    assert_eq!(got, want, "policy {} cube {cube:?}\ninput {input:#?}", p.policy_id);
                    replayed += 1;
                }
            }
        }
    }
    replayed
}

/// Policies exercising every supported construct, with and without warnings.
fn fixtures() -> Vec<&'static str> {
    vec![
        DEMO,
        r#"POLICY a { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }
POLICY b { WHEN send_refund.PROPOSED REQUIRE NOT (event.args.amount > 500) ON PASS ALLOW ON FAIL BLOCK }
POLICY c { WHEN send_refund.PROPOSED WHERE event.args.currency == "USD" WHERE event.args.amount > 600
  ON PASS WARN ON FAIL WARN }
POLICY d { WHEN send_refund.PROPOSED WHERE event.args.note EXISTS ON PASS WARN ON FAIL WARN }"#,
        r#"POLICY bulk_only { WHEN send_refund.PROPOSED REQUIRE event.args.amount >= 1000 ON PASS ALLOW ON FAIL BLOCK }
POLICY small_only { WHEN send_refund.PROPOSED REQUIRE event.args.amount <= 500 ON PASS ALLOW ON FAIL BLOCK }"#,
        r#"POLICY p { WHEN send_refund.PROPOSED WHERE event.args.currency IN ["USD", "EUR"] WHERE event.args.currency != "EUR"
  REQUIRE event.args.note EXISTS AND event.args.note != "skip"
  REQUIRE NOT event.args.urgent OR event.args.amount < 100
  ON PASS ALLOW ON FAIL BLOCK }"#,
        r#"POLICY p { WHEN send_refund.PROPOSED WHERE event.args.delay NOT EXISTS OR event.args.delay <= 5s
  REQUIRE event.args.customer.tier NOT IN ["banned", "frozen"]
  REQUIRE event.args.customer.score >= 0.5 AND event.args.customer.score < 3 / 4
  ON PASS ALLOW ON FAIL BLOCK }"#,
        r#"POLICY p { WHEN send_refund.PROPOSED
  REQUIRE event.args.note == NULL OR event.args.currency != NULL OR NOT event.args.urgent
  ON PASS ALLOW ON FAIL BLOCK }"#,
        r#"POLICY p { WHEN send_refund.PROPOSED WHERE env.mode == "strict" WHERE env.limit > -5
  REQUIRE event.metadata.agent_id != "bot" AND event.tool_call_id != "x"
  REQUIRE env.region IN ["eu", "us"] ON PASS ALLOW ON FAIL BLOCK }"#,
        r#"POLICY p { WHEN send_refund.PROPOSED WHERE event.args.amount > 100
  REQUIRE event.args.amount > 50 ON PASS ALLOW ON FAIL BLOCK }
POLICY q { WHEN send_refund.PROPOSED WHERE event.args.currency == "USD" WHERE event.args.currency == "EUR"
  REQUIRE event.args.urgent ON PASS ALLOW ON FAIL BLOCK }"#,
    ]
}

#[test]
fn models_replay_through_the_reference_evaluator() {
    let mut total = 0;
    for f in fixtures() {
        total += replay(&program(f).1);
    }
    assert!(total >= 30, "only {total} models replayed");
}

// ---- Warning soundness: random inputs never contradict a warning. ----

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next() % items.len()]
    }
}

fn literals(e: &ExprIr, out: &mut Vec<Value>) {
    match e {
        ExprIr::Literal { value } => {
            if let Ok(v) = crate::optimizer::reference::value::literal(value) {
                out.push(v);
            }
            if let LiteralIr::Number(n) = value {
                let x = Exact::parse(&n.numerator, &n.denominator).unwrap();
                for d in [Exact::new(1, 2).unwrap(), Exact::integer(1)] {
                    for op in [crate::policy_ir::BinaryOpIr::Add, crate::policy_ir::BinaryOpIr::Subtract] {
                        let v = crate::optimizer::reference::value::binary(op, Value::Number(x.clone()), Value::Number(d.clone()));
                        out.extend(v.ok());
                    }
                }
            }
        }
        ExprIr::Unary { expr, .. } => {
            literals(expr, out);
            if let Some(Ok(v)) = super::atoms::fold(e) {
                out.push(v);
            }
        }
        ExprIr::Binary { left, right, .. } => {
            literals(left, out);
            literals(right, out);
        }
        ExprIr::Array { items } => items.iter().for_each(|i| literals(i, out)),
        _ => {}
    }
}

/// A random value of `ty`, drawn mostly from the program's own constants.
fn random_value(rng: &mut Lcg, ty: &TypeIr, pool: &[Value]) -> Option<Value> {
    if let TypeIr::Optional { inner } = ty {
        return if rng.next().is_multiple_of(3) { None } else { random_value(rng, inner, pool) };
    }
    if let TypeIr::Object { fields } = ty {
        return Some(Value::Record(
            fields.iter().filter_map(|f| Some((f.name.clone(), random_value(rng, &f.ty, pool)?))).collect(),
        ));
    }
    let typed: Vec<Value> = pool
        .iter()
        .filter(|v| {
            matches!(
                (ty, v),
                (TypeIr::Number, Value::Number(_))
                    | (TypeIr::String, Value::String(_))
                    | (TypeIr::Boolean, Value::Boolean(_))
                    | (TypeIr::Duration, Value::Duration(_))
            )
        })
        .cloned()
        .chain(default_value(ty))
        .collect();
    let mut v = rng.pick(&typed).clone();
    if let (TypeIr::Duration, Value::Duration(d)) = (ty, &v) {
        v = Value::Duration(d + rng.next() % 3 - 1);
    }
    if let (TypeIr::Boolean, _) = (ty, &v) {
        v = Value::Boolean(rng.next().is_multiple_of(2));
    }
    Some(v)
}

fn random_record(rng: &mut Lcg, fields: &[FieldSchemaIr], pool: &[Value]) -> Value {
    Value::Record(fields.iter().filter_map(|f| Some((f.name.clone(), random_value(rng, &f.ty, pool)?))).collect())
}

fn severity(d: crate::policy_ir::DecisionIr) -> u8 {
    use crate::policy_ir::DecisionIr::*;
    match d {
        Allow => 0,
        Warn => 1,
        RequireHumanApproval => 2,
        Block => 3,
    }
}

fn assert_sound(policies: &str, seed: u64) {
    let (source, program) = program(policies);
    let report = check_compiled(&program, &source);
    let mut pool = Vec::new();
    for p in &program.bundle.policies {
        p.trigger.filters.iter().chain(&p.requirements).for_each(|e| literals(e, &mut pool));
    }
    let index = |id: &str| program.bundle.policies.iter().position(|p| p.policy_id == id).unwrap();
    let mut rng = Lcg(seed);
    for (t, tool) in program.tool_registry.iter().enumerate() {
        for _ in 0..400 {
            let Value::Record(mut payload) = Value::record([("args", random_record(&mut rng, &tool.args, &pool))]) else {
                unreachable!()
            };
            payload.insert(
                "metadata".into(),
                Value::record([("agent_id", rng.pick(&pool).clone()), ("run_id", Value::String("r".into()))]),
            );
            let env = random_record(&mut rng, program.environment.as_ref().map(|e| e.fields.as_slice()).unwrap_or(&[]), &pool);
            let input = Input {
                event: Event {
                    tool: tool.name.clone(),
                    status: EventStatus::Proposed,
                    step: 0,
                    timestamp: 0.into(),
                    tool_call_id: "c".into(),
                    payload,
                },
                history: Vec::new(),
                environment: env,
            };
            let eval = evaluate_ir(&program, &input);
            let outcome = |id: &str| eval.policies[index(id)].outcome;
            for f in report.findings.iter().filter(|f| f.tool == tool.name) {
                let p = &f.policies;
                let ok = match f.kind {
                    FindingKind::DeadPolicy => outcome(&p[0]) == Outcome::NotApplicable,
                    FindingKind::NeverPasses => outcome(&p[0]) != Outcome::Pass,
                    FindingKind::NeverFails => matches!(outcome(&p[0]), Outcome::NotApplicable | Outcome::Pass),
                    FindingKind::ConflictingPolicies => {
                        !(outcome(&p[0]) == Outcome::Pass && outcome(&p[1]) == Outcome::Pass)
                    }
                    FindingKind::CoveredPolicy => {
                        let d = |id: &str| eval.policies[index(id)].decision.map(severity);
                        d(&p[0]).is_none() || d(&p[1]) >= d(&p[0])
                    }
                    FindingKind::OutcomeIgnored
                    | FindingKind::DuplicatePolicy
                    | FindingKind::UnguardedTool
                    | FindingKind::UnknownAgent
                    | FindingKind::UnusedBinding => true,
                };
                assert!(ok, "{} contradicted (tool {t}) by {input:#?}\n{eval:#?}", f.kind.label());
            }
        }
    }
}

#[test]
fn random_inputs_never_contradict_a_warning() {
    for (i, f) in fixtures().into_iter().enumerate() {
        assert_sound(f, 7 + i as u64);
    }
}

// ---- The documented examples raise no warnings. ----

#[test]
fn documented_examples_are_quiet() {
    let doc = include_str!("../../../internal/docs/sensys-examples.mdx");
    let blocks: Vec<&str> = doc
        .split("```sensys")
        .skip(1)
        .map(|b| b.split("```").next().unwrap())
        .collect();
    assert!(blocks.len() > 1);
    let source = blocks.concat();
    let program = compile_sensys_source(&source, ctx()).unwrap();
    let report = check_compiled(&program, &source);
    assert!(report.findings.is_empty(), "{}", report.render_text());
}
