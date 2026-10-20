use super::test_support::Harness;
use super::*;
use crate::incremental_algebra::ir::{Demand, Recipe};
use crate::incremental_algebra::test_support::Data;
use crate::logical_plan::{ir::*, planner::build_logical_plan};
use crate::optimizer::{
    reference::{evaluate_ir, evaluate_plan_binding, Event, EventStatus, Input, Value},
    search::{optimize, OptimizerOptions},
};
use crate::policy_ir::CompiledPolicyProgramIr;
use crate::{compile_sensys_source_auto, CompiledSenSysArtifact, LoweringContext};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

fn context() -> LoweringContext {
    LoweringContext {
        policy_bundle_id: "test".into(),
        version: "1".into(),
        environment_id: "test".into(),
    }
}

fn source(body: &str) -> String {
    format!("SENSYS 2
    TOOL debit {{ ARGS {{ x: number y: number key: string opt: number? }} RESULT {{ ok: boolean }} }}
    TOOL approve {{ ARGS {{ x: number y: number key: string opt: number? }} RESULT {{ ok: boolean }} }}
    ENV {{ limit: number }} AGENTS {{ worker supervisor }}
    POLICY p {{ WHEN debit.PROPOSED {body}
    ON PASS ALLOW ON FAIL BLOCK ON MISSING WARN ON ERROR REQUIRE_HUMAN_APPROVAL }}")
}

fn compile(text: &str, optimized: bool) -> (CompiledPolicyProgramIr, ir::IncrementalDataflowPlan) {
    let CompiledSenSysArtifact::V2(ir) = compile_sensys_source_auto(text, context()).unwrap() else {
        panic!()
    };
    let logical = build_logical_plan(&ir).unwrap();
    let logical = if optimized {
        optimize(&logical, &OptimizerOptions::default())
            .unwrap()
            .alternatives
            .last()
            .unwrap()
            .plan
            .clone()
    } else {
        logical
    };
    let plan = build_incremental_plan(&logical).unwrap();
    validate_incremental_plan(&plan).unwrap();
    (ir, plan)
}

fn event(step: u64, tool: &str, x: i64, y: i64, optional: bool, status: EventStatus) -> Event {
    let mut args = BTreeMap::from([
        ("x".into(), Value::number(x)),
        ("y".into(), Value::number(y)),
        (
            "key".into(),
            Value::String(if x % 2 == 0 { "even" } else { "odd" }.into()),
        ),
    ]);
    if optional {
        args.insert("opt".into(), Value::number(x));
    }
    Event {
        tool: tool.into(),
        status,
        step,
        timestamp: (step * 1_000_000_000).into(),
        tool_call_id: format!("e{step}"),
        payload: BTreeMap::from([
            ("args".into(), Value::Record(args)),
            (
                "result".into(),
                if status == EventStatus::Completed {
                    Value::record([("ok", Value::Boolean(x >= 0))])
                } else {
                    Value::Null
                },
            ),
            (
                "metadata".into(),
                Value::record([
                    (
                        "agent_id",
                        Value::String(
                            if step.is_multiple_of(2) {
                                "supervisor"
                            } else {
                                "worker"
                            }
                            .into(),
                        ),
                    ),
                    ("run_id", Value::String("run".into())),
                ]),
            ),
        ]),
    }
}

fn input(rows: &[(i64, i64, bool)]) -> Input {
    Input {
        event: event(
            rows.len() as u64 + 1,
            "debit",
            4,
            1,
            true,
            EventStatus::Proposed,
        ),
        history: rows
            .iter()
            .enumerate()
            .map(|(i, &(x, y, opt))| {
                event(i as u64 + 1, "debit", x, y, opt, EventStatus::Completed)
            })
            .collect(),
        environment: Value::record([("limit", Value::number(5))]),
    }
}

fn check(harness: &mut Harness, ir: &CompiledPolicyProgramIr, input: &Input) {
    harness.advance(input);
    let oracle = evaluate_ir(ir, input);
    assert_eq!(
        harness.outcomes(),
        oracle
            .policies
            .iter()
            .map(|p| (p.outcome, p.decision))
            .collect::<Vec<_>>()
    );
    assert_eq!(harness.decision(), oracle.decision);
    // Compare every retained binding even if requirements short-circuited.
    let policies = harness.plan.source.bundle.policies.clone();
    for (i, policy) in policies.iter().enumerate() {
        for b in &policy.bindings {
            let expected = evaluate_plan_binding(policy, input, &b.name).value;
            let actual = harness
                .binding(i, &b.name, Demand::Value)
                .and_then(Data::value);
            assert_eq!(actual, expected, "binding {}", b.name);
        }
    }
}

#[test]
fn compiles_incremental_debug_report() {
    let source = "SENSYS 2 TOOL a { ARGS { x: number } } POLICY p { WHEN a.PROPOSED LET rows = SELECT ALL r.args.x FROM a.COMPLETED AS r BEFORE event.step REQUIRE rows EXISTS ON PASS ALLOW ON FAIL BLOCK }";
    let ctx = crate::LoweringContext {
        policy_bundle_id: "test".into(),
        version: "1".into(),
        environment_id: "test".into(),
    };
    let report = debug::compile_incremental_plan_debug_json(source, ctx).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&report).unwrap();
    assert_eq!(value["format"], "sensys.incremental-plan.debug.v1");
}

#[test]
fn compiled_queries_match_reference_after_every_append_and_proposal_change() {
    let queries = [
        ("SELECT ALL r.args.x FROM debit.COMPLETED AS r BEFORE event.step", false),
        ("SELECT DISTINCT r.args.x FROM debit.COMPLETED AS r BEFORE event.step", false),
        ("SELECT LATEST r FROM debit.COMPLETED AS r BEFORE event.step", true),
        ("SELECT FIRST r.args.x FROM debit.COMPLETED AS r BEFORE event.step ORDER BY r.args.y DESC", true),
        ("SELECT SUM(r.args.x) FROM debit.COMPLETED AS r BEFORE event.step", true),
        ("SELECT COUNT() FROM debit.COMPLETED AS r WITHIN 2 STEPS", true),
        ("SELECT MIN(r.args.x) FROM debit.COMPLETED AS r WITHIN 2s", true),
        ("SELECT MAX(r.args.x) FROM debit.COMPLETED AS r BEFORE event.step", true),
        ("SELECT ALL r.args.x / r.args.y FROM debit.COMPLETED AS r BEFORE event.step", false),
        ("SELECT ALL { key: r.args.key total: SUM(r.args.x) n: COUNT() } FROM debit.COMPLETED AS r BEFORE event.step GROUP BY r.args.key HAVING COUNT() > 0", false),
        ("SELECT ALL { a: r.args.x b: s.args.x } FROM debit.COMPLETED AS r JOIN approve.COMPLETED AS s ON r.args.key == s.args.key BEFORE event.step", false),
        ("SELECT ALL r.args.opt FROM debit.COMPLETED AS r WHERE r.args.x < event.args.x AND r.args.y < env.limit BEFORE event.step", false),
        ("SELECT ALL [r.args.x, -r.args.y, +r.args.x] FROM debit.COMPLETED AS r BEFORE event.step", false),
        ("SELECT COUNT() FROM debit.FAILED AS r WHERE r.metadata.agent_id == \"worker\" BEFORE event.step", true),
    ];
    let rows = [(2, 1, true), (-1, 2, false), (2, 0, true), (5, 3, true)];
    for optimized in [false, true] {
        for (query, scalar) in queries {
            let requirement = if scalar {
                "rows == rows"
            } else {
                "ALL(v IN rows, v == v)"
            };
            let text = source(&format!("LET rows = {query} REQUIRE {requirement}"));
            let (ir, plan) = compile(&text, optimized);
            let mut harness = Harness::new(plan);
            for n in 0..=rows.len() {
                let mut inp = input(&rows[..n]);
                if n > 1 {
                    inp.history[1].tool = "approve".into();
                    inp.history[1].status = EventStatus::Completed;
                }
                if n > 3 {
                    inp.history[3].status = EventStatus::Failed;
                }
                check(&mut harness, &ir, &inp);
                inp.event = event(n as u64 + 6, "debit", -2, 1, true, EventStatus::Proposed);
                inp.environment = Value::record([("limit", Value::number(1))]);
                check(&mut harness, &ir, &inp);
            }
        }
    }
}

#[test]
fn lazy_bindings_preserve_presence_value_and_short_circuit_demands() {
    for optimized in [false, true] {
        for requirement in [
            "rows EXISTS",
            "TRUE OR ALL(v IN rows, v > 0)",
            "FALSE AND ALL(v IN rows, v > 0)",
            "ANY(v IN rows, v > 0)",
            "NONE(v IN rows, v > 0)",
        ] {
            let text = source(&format!("LET unused = SELECT SUM(r.args.x / r.args.y) FROM debit.COMPLETED AS r BEFORE event.step LET rows = SELECT ALL r.args.x / r.args.y FROM debit.COMPLETED AS r BEFORE event.step REQUIRE {requirement}"));
            let (ir, plan) = compile(&text, optimized);
            let mut h = Harness::new(plan);
            let inp = input(&[(1, 0, true)]);
            h.advance(&inp);
            assert_eq!(
                h.outcomes(),
                evaluate_ir(&ir, &inp)
                    .policies
                    .iter()
                    .map(|p| (p.outcome, p.decision))
                    .collect::<Vec<_>>()
            );
            if h.plan.policies[0].bindings.iter().any(|b| b.name == "rows") {
                let first_presence = h.binding(0, "rows", Demand::Presence);
                let _ = h.binding(0, "rows", Demand::Value);
                assert_eq!(h.binding(0, "rows", Demand::Presence), first_presence);
            }
        }
    }
}

#[test]
fn earlier_binding_reads_are_lazy_and_change_with_history() {
    let text = source("LET total = SELECT SUM(r.args.x) FROM debit.COMPLETED AS r BEFORE event.step
        LET rows = SELECT ALL { x: r.args.x sum: total } FROM debit.COMPLETED AS r WHERE r.args.x <= total BEFORE event.step
        LET picked = SELECT FIRST v FROM rows AS v ORDER BY v.x DESC
        REQUIRE rows EXISTS REQUIRE picked EXISTS REQUIRE picked.sum == total");
    for optimized in [false, true] {
        let (ir, plan) = compile(&text, optimized);
        let mut h = Harness::new(plan);
        for rows in [
            vec![],
            vec![(1, 1, true)],
            vec![(1, 1, true), (4, 1, true)],
            vec![(1, 1, true), (4, 1, true), (-10, 1, true)],
        ] {
            check(&mut h, &ir, &input(&rows));
        }
    }
}

#[test]
fn independent_join_scopes_and_stable_binding_positions() {
    let text = source(
        "LET base = SELECT ALL r FROM debit.COMPLETED AS r BEFORE event.step
        LET rows = SELECT ALL { left: v.args.x right: a.args.x }
        FROM base AS v JOIN approve.COMPLETED AS a WITHIN 2s ON v.args.key == a.args.key
        ORDER BY a.args.x DESC
        REQUIRE ALL(v IN rows, v.left == v.left)",
    );
    let (ir, plan) = compile(&text, true);
    let mut h = Harness::new(plan);
    let mut inp = input(&[(2, 1, true), (4, 1, true), (2, 1, true)]);
    inp.history[2].tool = "approve".into();
    check(&mut h, &ir, &inp);
    inp.event.step = 10;
    inp.event.timestamp = 10_000_000_000u64.into();
    check(&mut h, &ir, &inp);
}

#[test]
fn validation_rejects_corrupted_contracts_mappings_and_formulas() {
    let (_, plan) = compile(&source("LET rows = SELECT ALL r.args.x FROM debit.COMPLETED AS r BEFORE event.step REQUIRE ALL(v IN rows, v > 0)"), true);
    let mut bad = plan.clone();
    bad.version = 42;
    assert!(validate_incremental_plan(&bad).is_err());
    let mut bad = plan.clone();
    bad.policies.clear();
    assert!(validate_incremental_plan(&bad).is_err());
    let mut bad = plan.clone();
    bad.policies[0].functions.clear();
    assert!(validate_incremental_plan(&bad).is_err());
    let mut bad = plan.clone();
    bad.policies[0].nodes[0].incremental.0 = usize::MAX;
    assert!(validate_incremental_plan(&bad).is_err());
    let mut bad = plan.clone();
    bad.policies[0].program.formulas[0].recipe = Recipe::Deferred;
    assert!(validate_incremental_plan(&bad).is_err());
    let mut bad = plan.clone();
    bad.policies[0].bindings[0].root.0 = usize::MAX;
    assert!(validate_incremental_plan(&bad).is_err());
    let mut bad = plan.clone();
    bad.policies[0]
        .functions
        .values_mut()
        .next()
        .unwrap()
        .contract
        .effect = crate::incremental_algebra::ir::Effect::MayFault;
    assert!(validate_incremental_plan(&bad).is_err());
    let mut source = plan.source.clone();
    source.bundle.policies[0].nodes[0].id.0 = u32::MAX;
    assert!(build_incremental_plan(&source).is_err());
}

#[test]
fn debug_serialization_is_repeatable_and_leaves_canonical_ir_unchanged() {
    let text = source(
        "LET rows = SELECT COUNT() FROM debit.COMPLETED AS r BEFORE event.step REQUIRE rows < 5",
    );
    let before =
        crate::to_canonical_cbor(&compile_sensys_source_auto(&text, context()).unwrap()).unwrap();
    let a = debug::compile_incremental_plan_debug_json(&text, context()).unwrap();
    let b = debug::compile_incremental_plan_debug_json(&text, context()).unwrap();
    assert_eq!(a, b);
    assert_eq!(
        before,
        crate::to_canonical_cbor(&compile_sensys_source_auto(&text, context()).unwrap()).unwrap()
    );
    assert!(debug::compile_incremental_plan_debug_json("tool a { args {} }", context()).is_err());
}

#[test]
fn all_twelve_operators_have_exercised_translations() {
    let text = source("LET base = SELECT DISTINCT r.args.key FROM debit.COMPLETED AS r WHERE r.args.x > 0 BEFORE event.step
        LET grouped = SELECT ALL { key: r.args.key n: COUNT() } FROM debit.COMPLETED AS r BEFORE event.step GROUP BY r.args.key HAVING COUNT() > 0
        LET rows = SELECT FIRST { key: b x: a.args.x } FROM base AS b JOIN approve.COMPLETED AS a ON b == a.args.key BEFORE event.step ORDER BY a.args.x DESC
        REQUIRE rows == rows REQUIRE ALL(g IN grouped, g.n > 0)");
    let mut covered = BTreeSet::new();
    for optimized in [false, true] {
        let (_, plan) = compile(&text, optimized);
        for node in &plan.source.bundle.policies[0].nodes {
            covered.insert(match node.operator {
                LogicalOperator::Scan { .. } => "Scan",
                LogicalOperator::BindingRef { .. } => "BindingRef",
                LogicalOperator::TemporalFilter { .. } => "TemporalFilter",
                LogicalOperator::Filter { .. } => "Filter",
                LogicalOperator::Join { .. } => "Join",
                LogicalOperator::Aggregate { .. } => "Aggregate",
                LogicalOperator::Sort { .. } => "Sort",
                LogicalOperator::Limit { .. } => "Limit",
                LogicalOperator::TopK { .. } => "TopK",
                LogicalOperator::Project { .. } => "Project",
                LogicalOperator::Distinct { .. } => "Distinct",
                LogicalOperator::Materialize { .. } => "Materialize",
            });
        }
    }
    assert_eq!(covered.len(), 12, "{covered:?}");
}

#[test]
fn missing_errors_and_temporal_expressions_preserve_evaluation_order() {
    let bodies = [
        "LET rows = SELECT SUM(r.args.opt) FROM debit.COMPLETED AS r BEFORE event.step REQUIRE rows > 0",
        "LET rows = SELECT SUM(r.args.opt / r.args.y) FROM debit.COMPLETED AS r BEFORE event.step REQUIRE rows > 0",
        "LET rows = SELECT ALL COUNT() FROM debit.COMPLETED AS r BEFORE event.step GROUP BY r.args.opt, r.args.x / r.args.y REQUIRE rows EXISTS",
        "LET rows = SELECT FIRST r FROM debit.COMPLETED AS r BEFORE event.step ORDER BY r.args.opt, r.args.x / r.args.y REQUIRE rows == rows",
        "LET rows = SELECT ALL event.metadata.timestamp - r.metadata.timestamp FROM debit.COMPLETED AS r WITHIN 2s REQUIRE ALL(d IN rows, d <= 2s)",
        "LET rows = SELECT ALL r.args.opt == NULL FROM debit.COMPLETED AS r BEFORE event.step REQUIRE ALL(v IN rows, v == v)",
        "LET rows = SELECT ALL NOT (r.args.x IN [0, 2]) FROM debit.COMPLETED AS r BEFORE event.step REQUIRE NONE(v IN rows, v == FALSE)",
    ];
    for body in bodies {
        for optimized in [false, true] {
            let (ir, plan) = compile(&source(body), optimized);
            let mut h = Harness::new(plan);
            for rows in [
                vec![],
                vec![(2, 1, false)],
                vec![(2, 1, false), (2, 0, true)],
                vec![(2, 1, true), (2, 1, true)],
            ] {
                check(&mut h, &ir, &input(&rows));
            }
        }
    }
}

#[test]
fn trigger_filters_effects_and_multiple_policies_remain_control_flow() {
    let text = format!("{} POLICY q {{ WHEN approve.PROPOSED REQUIRE FALSE ON PASS ALLOW ON FAIL WARN }}
        POLICY strict {{ WHEN debit.PROPOSED WHERE event.args.x > 20 REQUIRE FALSE ON PASS ALLOW ON FAIL BLOCK }}",
        source("LET rows = SELECT ALL r.args.x / r.args.y FROM debit.COMPLETED AS r BEFORE event.step REQUIRE ALL(v IN rows, v > 0)")
            .replace("WHEN debit.PROPOSED", "WHEN debit.PROPOSED WHERE event.args.x > 0"));
    let (ir, plan) = compile(&text, true);
    let mut h = Harness::new(plan);
    for (tool, amount) in [("debit", -1), ("debit", 1), ("debit", 30), ("approve", 1)] {
        let mut inp = input(&[(1, 0, true)]);
        inp.event.tool = tool.into();
        if let Some(Value::Record(fields)) = inp.event.payload.get_mut("args") {
            fields.insert("x".into(), Value::number(amount));
        }
        check(&mut h, &ir, &inp);
    }
}

#[test]
fn function_bindings_are_not_eager_inputs_and_faults_are_not_append_work() {
    let text = source("LET dangerous = SELECT SUM(r.args.x / r.args.y) FROM debit.COMPLETED AS r BEFORE event.step
        LET rows = SELECT ALL r.args.x FROM debit.COMPLETED AS r WHERE r.args.x > 0 OR dangerous > 0 BEFORE event.step
        REQUIRE rows EXISTS");
    let (ir, plan) = compile(&text, false);
    let mut h = Harness::new(plan);
    let inp = input(&[(1, 0, true)]);
    h.advance(&inp);
    assert_eq!(
        h.outcomes(),
        evaluate_ir(&ir, &inp)
            .policies
            .iter()
            .map(|p| (p.outcome, p.decision))
            .collect::<Vec<_>>()
    );
    let dangerous = h.plan.policies[0]
        .bindings
        .iter()
        .find(|b| b.name == "dangerous")
        .unwrap()
        .root;
    let function = h.plan.policies[0]
        .functions
        .values()
        .find(|f| !f.bindings.is_empty())
        .unwrap();
    assert!(function.contract.context_dependent);
    assert!(h.plan.policies[0]
        .program
        .source
        .nodes
        .iter()
        .filter(|op| op
            .functions()
            .iter()
            .any(|f| f.name == function.contract.name))
        .all(|op| !op.inputs().contains(&dangerous)));
    let dangerous_names = h.plan.policies[0]
        .functions
        .keys()
        .filter(|name| name.contains("aggregate_"))
        .collect::<Vec<_>>();
    assert!(dangerous_names
        .iter()
        .all(|name| !h.executors[0].calls.contains(name)));
}

#[test]
fn demand_order_is_independent_even_after_projection_fault() {
    let (ir, plan) = compile(&source("LET rows = SELECT ALL r.args.x / r.args.y FROM debit.COMPLETED AS r BEFORE event.step REQUIRE rows EXISTS"), false);
    for value_first in [false, true] {
        let mut h = Harness::new(plan.clone());
        h.advance(&input(&[(1, 0, true)]));
        if value_first {
            assert!(h.binding(0, "rows", Demand::Value).is_err());
        }
        assert_eq!(
            h.binding(0, "rows", Demand::Presence),
            Ok(Data::Presence(true))
        );
        assert!(h.binding(0, "rows", Demand::Value).is_err());
        assert_eq!(
            h.binding(0, "rows", Demand::Presence),
            Ok(Data::Presence(true))
        );
        assert_eq!(
            h.outcomes(),
            evaluate_ir(&ir, &input(&[(1, 0, true)]))
                .policies
                .iter()
                .map(|p| (p.outcome, p.decision))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn generated_fixed_graphs_really_use_delta_equations_and_group_updates() {
    let text = source("LET joined = SELECT ALL { x: r.args.x y: a.args.x } FROM debit.COMPLETED AS r
        JOIN approve.COMPLETED AS a ON r.args.key == a.args.key WHERE r.args.x >= 0
        LET groups = SELECT ALL { key: r.args.key n: COUNT() } FROM debit.COMPLETED AS r GROUP BY r.args.key
        LET unique_values = SELECT DISTINCT r.args.x FROM debit.COMPLETED AS r
        REQUIRE ALL(v IN joined, v.x >= 0) REQUIRE ALL(v IN groups, v.n > 0) REQUIRE ALL(v IN unique_values, v == v)");
    let (ir, plan) = compile(&text, true);
    let formulas = &plan.policies[0].program.formulas;
    assert!(formulas.iter().any(|f| matches!(
        f.recipe,
        Recipe::Equation(crate::incremental_algebra::ir::Equation::Add(_))
    )));
    assert!(formulas
        .iter()
        .any(|f| matches!(f.recipe, Recipe::GroupReplacement { .. })));
    assert!(formulas
        .iter()
        .any(|f| matches!(f.recipe, Recipe::DistinctReplacement)));
    let mut h = Harness::new(plan);
    let mut inp = input(&[]);
    check(&mut h, &ir, &inp);
    // Both join sides change in one update; the delta/delta term is necessary.
    for k in 0..3 {
        inp.history.push(event(
            k * 2 + 1,
            "debit",
            2,
            1,
            true,
            EventStatus::Completed,
        ));
        inp.history.push(event(
            k * 2 + 2,
            "approve",
            4,
            1,
            true,
            EventStatus::Completed,
        ));
        inp.event = event(k * 2 + 3, "debit", 2, 1, true, EventStatus::Proposed);
        check(&mut h, &ir, &inp);
    }
}

#[test]
fn shared_nodes_are_mapped_once_and_do_not_merge_binding_identity() {
    let text = source(
        "LET first = SELECT ALL r.args.x FROM debit.COMPLETED AS r
        LET second = SELECT ALL r.args.x FROM debit.COMPLETED AS r
        REQUIRE ALL(v IN first, v > 0) REQUIRE ALL(v IN second, v > 0)",
    );
    let (ir, plan) = compile(&text, true);
    let mappings = &plan.policies[0].nodes;
    assert_eq!(
        mappings
            .iter()
            .map(|m| m.logical)
            .collect::<BTreeSet<_>>()
            .len(),
        mappings.len()
    );
    assert_eq!(plan.policies[0].bindings.len(), 2);
    let mut h = Harness::new(plan);
    check(&mut h, &ir, &input(&[(1, 1, true), (2, 1, true)]));
}

#[test]
fn aggregate_absence_is_checked_after_all_member_expressions() {
    let text = source(
        "LET rows = SELECT SUM(r.args.raw.value) FROM debit.COMPLETED AS r REQUIRE rows > 0",
    )
    .replace("opt: number?", "opt: number? raw: any?");
    let (ir, plan) = compile(&text, true);
    let mut h = Harness::new(plan);
    let mut inp = input(&[(1, 1, true), (2, 1, true)]);
    // First argument evaluates to Missing; the second expression raises an
    // ERROR before reduction may require/check the first argument's value.
    if let Some(Value::Record(args)) = inp.history[1].payload.get_mut("args") {
        args.insert("raw".into(), Value::number(1));
    }
    check(&mut h, &ir, &inp);
    assert_eq!(
        h.outcomes()[0].0,
        crate::optimizer::reference::Outcome::Error
    );
    inp.history.pop();
    check(&mut h, &ir, &inp);
    assert_eq!(
        h.outcomes()[0].0,
        crate::optimizer::reference::Outcome::Missing
    );
}

#[test]
fn empty_join_left_does_not_hide_right_binding_failure() {
    let text = source(
        "LET bad = SELECT ALL a.args.x / a.args.y FROM approve.COMPLETED AS a
        LET rows = SELECT ALL r.args.x FROM debit.COMPLETED AS r JOIN bad AS b ON r.args.x == b
        REQUIRE rows EXISTS",
    );
    let (ir, plan) = compile(&text, true);
    let mut h = Harness::new(plan);
    let mut inp = input(&[(1, 0, true)]);
    inp.history[0].tool = "approve".into();
    check(&mut h, &ir, &inp);
    assert_eq!(
        h.outcomes()[0].0,
        crate::optimizer::reference::Outcome::Error
    );
}

#[test]
fn collection_quantifiers_do_not_visit_later_faulting_predicates() {
    for requirement in [
        "ANY(v IN rows, 1 / v > 0)",
        "ALL(v IN rows, 1 / v < 0)",
        "NONE(v IN rows, 1 / v > 0)",
    ] {
        let text = source(&format!(
            "LET rows = SELECT ALL r.args.y FROM debit.COMPLETED AS r REQUIRE {requirement}"
        ));
        let (ir, plan) = compile(&text, true);
        let mut h = Harness::new(plan);
        check(&mut h, &ir, &input(&[(1, 1, true), (1, 0, true)]));
        assert!(!matches!(
            h.outcomes()[0].0,
            crate::optimizer::reference::Outcome::Error
        ));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    #[test]
    fn generated_policies_and_histories_match_reference(
        rows in prop::collection::vec((-5i64..6, -2i64..3, any::<bool>()), 0..9),
        kind in 0usize..7,
        threshold in -4i64..5,
    ) {
        let (projection, scalar) = match kind {
            0 => ("ALL r.args.x", false), 1 => ("DISTINCT r.args.x", false),
            2 => ("SUM(r.args.x)", true), 3 => ("COUNT()", true),
            4 => ("LATEST r.args.x", true), 5 => ("ALL r.args.x / r.args.y", false), _ => ("ALL r.args.opt", false),
        };
        let req = if scalar { "rows == rows" } else { "ALL(v IN rows, v == v)" };
        let text = source(&format!("LET rows = SELECT {projection} FROM debit.COMPLETED AS r WHERE r.args.x >= {threshold} BEFORE event.step REQUIRE {req}"));
        let (ir, plan) = compile(&text, true);
        let mut h = Harness::new(plan);
        for n in 0..=rows.len() { check(&mut h, &ir, &input(&rows[..n])); }
    }
}
