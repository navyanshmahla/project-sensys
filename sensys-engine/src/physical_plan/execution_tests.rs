//! Differential execution and work-bound regressions for physical instructions.
use super::{
    dataflow::*,
    ir::*,
    planner::{build_physical_plan, PlanningMode},
    test_executor::Executor,
    validate::validate_physical_plan,
};
use crate::incremental_algebra::{ir as a, test_support::Data};
use crate::incremental_plan::build_incremental_plan;
use crate::logical_plan::planner::build_logical_plan;
use crate::optimizer::{
    reference::{evaluate_ir, evaluate_plan_binding, Event, EventStatus, Input, Value},
    search::{optimize, OptimizerOptions},
};
use crate::policy_ir::CompiledPolicyProgramIr;
use crate::{compile_sensys_source, LoweringContext};
use proptest::prelude::*;
use std::collections::BTreeMap;

fn compile(body: &str, optimize_first: bool) -> (CompiledPolicyProgramIr, PhysicalProgramPlan) {
    let text = format!("SENSYS 1
        TOOL observe {{ ARGS {{ customer: string amount: number divisor: number note: number? }} RESULT {{ ok: boolean }} }}
        TOOL pay {{ ARGS {{ customer: string amount: number divisor: number }} RESULT {{ ok: boolean }} }}
        ENV {{ limit: number }} AGENTS {{ worker supervisor }}
        POLICY p {{ WHEN pay.PROPOSED {body} ON PASS ALLOW ON FAIL BLOCK ON MISSING WARN ON ERROR REQUIRE_HUMAN_APPROVAL }}");
    let ir = compile_sensys_source(
        &text,
        LoweringContext {
            policy_bundle_id: "physical".into(),
            version: "2".into(),
            environment_id: "test".into(),
        },
    )
    .unwrap();
    let logical = build_logical_plan(&ir).unwrap();
    let logical = if optimize_first {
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
    let incremental = build_incremental_plan(&logical).unwrap();
    let physical = build_physical_plan(&incremental).unwrap().plan;
    validate_physical_plan(&incremental, &physical, PlanningMode::Standard).unwrap();
    (ir, physical)
}

pub(super) fn event(
    step: u64,
    tool: &str,
    amount: i64,
    divisor: i64,
    customer: &str,
    optional: bool,
    status: EventStatus,
) -> Event {
    let mut args = BTreeMap::from([
        ("customer".into(), Value::String(customer.into())),
        ("amount".into(), Value::number(amount)),
        ("divisor".into(), Value::number(divisor)),
    ]);
    if optional {
        args.insert("note".into(), Value::number(amount));
    }
    Event {
        tool: tool.into(),
        step,
        status,
        timestamp: (step * 1_000_000_000).into(),
        tool_call_id: format!("e{step}"),
        payload: BTreeMap::from([
            ("args".into(), Value::Record(args)),
            (
                "result".into(),
                Value::record([("ok", Value::Boolean(amount >= 0))]),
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

fn input(history: &[Event], customer: &str, jump: u64) -> Input {
    let step = history.last().map_or(0, |e| e.step) + jump;
    Input {
        history: history.to_vec(),
        event: event(step, "pay", 2, 1, customer, true, EventStatus::Proposed),
        environment: Value::record([("limit", Value::number(15))]),
    }
}

pub(super) fn check(exec: &mut Executor, ir: &CompiledPolicyProgramIr, inp: &Input) {
    exec.set_context(inp);
    let expected = evaluate_ir(ir, inp);
    crate::core_ir::tests::parity::assert_parity(ir, inp);
    assert_eq!(
        exec.outcomes(),
        expected
            .policies
            .iter()
            .map(|p| (p.outcome, p.decision))
            .collect::<Vec<_>>()
    );
    // Only roots retained by physical demand analysis can be read.
    let source = exec.plan.source.clone();
    for (pi, policy) in source.bundle.policies.iter().enumerate() {
        for (id, _) in exec.plan.dataflow[pi].bindings.clone() {
            let b = &policy.bindings[id.0 as usize];
            let expected = evaluate_plan_binding(policy, inp, &b.name).value;
            assert_eq!(
                exec.binding(pi, &b.name, a::Demand::Value)
                    .and_then(Data::value),
                expected,
                "binding {}",
                b.name
            );
        }
    }
}

#[test]
fn physical_instructions_match_reference_across_append_and_decision_changes() {
    let bodies = [
        "LET rows = SELECT ALL r FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
        "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer AND r.args.amount < env.limit WITHIN 3 STEPS REQUIRE ALL(v IN rows, v > 0)",
        "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WITHIN 2s REQUIRE ALL(v IN rows, v > 0)",
        "LET rows = SELECT LATEST r FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer REQUIRE rows EXISTS REQUIRE rows.result.ok == TRUE",
        "LET rows = SELECT { n: COUNT() total: SUM(r.args.amount) low: MIN(r.args.amount) high: MAX(r.args.amount) } FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer BEFORE event.step REQUIRE rows.total < env.limit",
        "LET rows = SELECT SUM(r.args.amount) FROM observe.COMPLETED AS r WHERE r.args.amount > event.args.amount WITHIN 3s REQUIRE rows < env.limit",
        "LET rows = SELECT ALL r.args.amount / r.args.divisor FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
        "LET rows = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r ORDER BY r.args.amount / r.args.divisor DESC REQUIRE rows == rows",
        "LET rows = SELECT ALL { c: r.args.customer total: SUM(r.args.amount) } FROM observe.COMPLETED AS r GROUP BY r.args.customer HAVING COUNT() > 0 REQUIRE ALL(v IN rows, v.total < env.limit)",
        "LET rows = SELECT DISTINCT r.args.amount FROM observe.COMPLETED AS r WHERE r.args.amount >= 0 REQUIRE ALL(v IN rows, v >= 0)",
        "LET rows = SELECT COUNT() FROM observe.FAILED AS r WHERE r.metadata.agent_id == \"worker\" BEFORE event.step REQUIRE rows < 3",
        "LET rows = SELECT ALL a.args.amount FROM observe.COMPLETED AS a JOIN pay.COMPLETED AS b ON a.args.customer == b.args.customer AND b.args.amount > event.args.amount WITHIN 3s REQUIRE rows EXISTS",
        "LET base = SELECT ALL r.args.amount FROM observe.COMPLETED AS r LET rows = SELECT DISTINCT v FROM base AS v REQUIRE rows EXISTS",
        "LET total = SELECT SUM(r.args.amount) FROM observe.COMPLETED AS r LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.amount < total REQUIRE rows EXISTS",
    ];
    let events = [
        event(1, "observe", 2, 1, "a", true, EventStatus::Completed),
        event(2, "pay", 4, 1, "a", true, EventStatus::Completed),
        event(3, "observe", 2, 0, "b", false, EventStatus::Completed),
        event(4, "observe", -1, 1, "a", true, EventStatus::Failed),
        event(5, "observe", 5, 1, "a", true, EventStatus::Completed),
    ];
    for body in bodies {
        for optimize in [false, true] {
            let (ir, plan) = compile(body, optimize);
            let mut exec = Executor::new(plan);
            for n in 0..=events.len() {
                if n > 0 {
                    exec.append(&events[n - 1..n]).unwrap();
                }
                for customer in ["a", "b", "absent"] {
                    check(&mut exec, &ir, &input(&events[..n], customer, 1));
                    let mut inp = input(&events[..n], customer, 8);
                    inp.environment = Value::record([("limit", Value::number(1))]);
                    check(&mut exec, &ir, &inp);
                }
            }
        }
    }
}

#[test]
fn fixed_join_changes_feed_grouped_count_sum_and_extrema() {
    let body = "LET rows = SELECT ALL { c: a.args.customer n: COUNT() total: SUM(a.args.amount) low: MIN(b.args.amount) high: MAX(b.args.amount) }
        FROM observe.COMPLETED AS a JOIN pay.COMPLETED AS b ON a.args.customer == b.args.customer
        GROUP BY a.args.customer HAVING COUNT() > 0 REQUIRE ALL(v IN rows, v.total < env.limit)";
    let (ir, plan) = compile(body, true);
    assert!(plan.dataflow[0]
        .nodes
        .iter()
        .any(|n| matches!(&n.algorithm,FlowAlgorithm::DeltaJoin { keys } if !keys.is_empty())));
    assert!(plan.dataflow[0]
        .nodes
        .iter()
        .any(|n| matches!(n.algorithm, FlowAlgorithm::KeyedAggregate)));
    assert!(plan.dataflow[0].edges.iter().any(|e| matches!(
        plan.dataflow[0].nodes[e.from.0].algorithm,
        FlowAlgorithm::DeltaJoin { .. }
    ) && matches!(
        plan.dataflow[0].nodes[e.to.0].algorithm,
        FlowAlgorithm::KeyedAggregate
    )));
    let join = plan.dataflow[0]
        .nodes
        .iter()
        .find(|n| matches!(n.algorithm, FlowAlgorithm::DeltaJoin { .. }))
        .unwrap();
    assert_eq!(join.state, Some(FlowState::JoinInputs));
    assert!(
        !join.retain_output,
        "count consumes join changes, not stored joined pairs"
    );
    assert!(plan
        .states
        .iter()
        .all(|s| s.retention == Retention::TransientInput));
    let mut exec = Executor::new(plan);
    let mut history = Vec::new();
    for batch in 0..4 {
        let start = batch * 2 + 1;
        let pair = [
            event(start, "observe", 2, 1, "a", true, EventStatus::Completed),
            event(start + 1, "pay", 3, 1, "a", true, EventStatus::Completed),
        ];
        exec.append(&pair).unwrap();
        history.extend(pair);
        check(&mut exec, &ir, &input(&history, "a", 1));
    }
}

#[test]
fn ordered_and_distinct_updates_preserve_first_representatives() {
    for body in [
        "LET rows = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r ORDER BY r.args.amount DESC REQUIRE rows == rows",
        "LET rows = SELECT DISTINCT r.args.customer FROM observe.COMPLETED AS r ORDER BY r.args.amount DESC REQUIRE ALL(v IN rows, v == v)",
        "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r ORDER BY r.args.amount DESC REQUIRE ALL(v IN rows, v == v)",
    ] {
        let (ir,plan) = compile(body,true); let mut exec = Executor::new(plan); let mut history = Vec::new();
        for (i,(amount,c)) in [(1,"a"),(2,"b"),(3,"a"),(3,"b")].into_iter().enumerate() {
            let e = event(i as u64+1,"observe",amount,1,c,true,EventStatus::Completed); exec.append(std::slice::from_ref(&e)).unwrap(); history.push(e);
            check(&mut exec,&ir,&input(&history,"a",1));
        }
    }
}

#[test]
fn summaries_and_lookups_do_not_scan_unrelated_history() {
    let (ir,plan) = compile("LET total = SELECT SUM(r.args.amount) FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer BEFORE event.step REQUIRE total < env.limit",true);
    assert!(plan
        .states
        .iter()
        .all(|s| s.retention == Retention::SummaryPerKey));
    let mut exec = Executor::new(plan);
    let events = (1..=1000)
        .map(|s| {
            event(
                s,
                "observe",
                1,
                1,
                if s.is_multiple_of(2) { "a" } else { "b" },
                true,
                EventStatus::Completed,
            )
        })
        .collect::<Vec<_>>();
    exec.append(&events).unwrap();
    exec.metrics.rows_read = 0;
    check(&mut exec, &ir, &input(&events, "a", 1));
    assert_eq!(exec.metrics.rows_read, 0);
    let (_,plan) = compile("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer REQUIRE rows EXISTS",true);
    let mut exec = Executor::new(plan);
    exec.append(&events).unwrap();
    exec.metrics.rows_read = 0;
    exec.set_context(&input(&events, "absent", 1));
    exec.outcomes();
    assert_eq!(exec.metrics.rows_read, 0);
    exec.set_context(&input(&events, "a", 1));
    exec.outcomes();
    assert_eq!(exec.metrics.rows_read, 500);
}

#[test]
fn physical_validation_rejects_update_graph_tampering() {
    let (_, plan) = compile(
        "LET rows = SELECT DISTINCT r.args.amount FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
        false,
    );
    let mut bad = plan.clone();
    bad.dataflow[0].append_order.clear();
    assert!(validate_physical_plan(&plan.incremental, &bad, PlanningMode::Standard).is_err());
    let mut bad = plan.clone();
    bad.dataflow[0].edges.clear();
    assert!(validate_physical_plan(&plan.incremental, &bad, PlanningMode::Standard).is_err());
    let mut bad = plan.clone();
    bad.dataflow[0].nodes[0].incremental.0 = usize::MAX;
    assert!(validate_physical_plan(&plan.incremental, &bad, PlanningMode::Standard).is_err());
    let mut bad = plan.clone();
    bad.incremental.policies[0].functions.clear();
    assert!(validate_physical_plan(&plan.incremental, &bad, PlanningMode::Standard).is_err());
    let mut bad = plan.clone();
    bad.dataflow[0].nodes[0].algorithm = FlowAlgorithm::DeltaFilter;
    assert!(validate_physical_plan(&plan.incremental, &bad, PlanningMode::Standard).is_err());
}

#[test]
fn derived_group_replacements_reach_having_and_ordered_consumers() {
    let (ir, plan) = compile(
        "LET rows = SELECT ALL { c: a.args.customer n: COUNT() }
        FROM observe.COMPLETED AS a JOIN pay.COMPLETED AS b ON a.args.customer == b.args.customer
        GROUP BY a.args.customer HAVING COUNT() > 1 ORDER BY COUNT() DESC
        REQUIRE ALL(v IN rows, v.n > 1)",
        true,
    );
    assert!(plan.dataflow[0]
        .nodes
        .iter()
        .any(|n| matches!(n.algorithm, FlowAlgorithm::DeltaFilter)));
    let mut exec = Executor::new(plan);
    let mut history = Vec::new();
    for (i, (tool, customer)) in [
        ("observe", "a"),
        ("pay", "a"),
        ("observe", "b"),
        ("pay", "b"),
        ("observe", "a"),
        ("observe", "b"),
        ("pay", "a"),
    ]
    .into_iter()
    .enumerate()
    {
        let e = event(
            i as u64 + 1,
            tool,
            2,
            1,
            customer,
            true,
            EventStatus::Completed,
        );
        exec.append(std::slice::from_ref(&e)).unwrap();
        history.push(e);
        check(&mut exec, &ir, &input(&history, "a", 1));
    }
}

#[test]
fn global_empty_join_count_initializes_without_events() {
    let (ir,plan) = compile("LET n = SELECT COUNT() FROM observe.COMPLETED AS a JOIN pay.COMPLETED AS b ON a.args.customer == b.args.customer REQUIRE n == 0",true);
    let mut exec = Executor::new(plan);
    check(&mut exec, &ir, &input(&[], "a", 1));
    assert_eq!(
        exec.binding(0, "n", a::Demand::Value)
            .unwrap()
            .value()
            .unwrap(),
        Value::number(0)
    );
}

#[test]
fn fallible_work_is_lazy_and_presence_is_not_poisoned_by_value_faults() {
    for optimized in [false, true] {
        let (ir,plan) = compile("LET rows = SELECT ALL r.args.amount / r.args.divisor FROM observe.COMPLETED AS r REQUIRE rows EXISTS",optimized);
        let mut exec = Executor::new(plan);
        let events = [event(1, "observe", 1, 0, "a", true, EventStatus::Completed)];
        exec.append(&events).unwrap();
        let inp = input(&events, "a", 1);
        exec.set_context(&inp);
        // Optimizer may erase the unobserved projection; the unoptimized path
        // must preserve both the faulting value and successful presence read.
        if !optimized {
            assert!(exec.binding(0, "rows", a::Demand::Value).is_err());
        }
        assert_eq!(
            exec.binding(0, "rows", a::Demand::Presence),
            Ok(Data::Presence(true))
        );
        assert_eq!(
            exec.outcomes(),
            evaluate_ir(&ir, &inp)
                .policies
                .iter()
                .map(|p| (p.outcome, p.decision))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn shared_summary_and_history_consumers_keep_required_rows() {
    let (ir, plan) = compile(
        "LET total = SELECT SUM(r.args.amount) FROM observe.COMPLETED AS r
        LET rows = SELECT ALL r.args.amount / r.args.divisor FROM observe.COMPLETED AS r
        REQUIRE total < env.limit REQUIRE ALL(v IN rows, v > 0)",
        true,
    );
    assert!(plan
        .states
        .iter()
        .any(|s| s.retention == Retention::SummaryPerKey));
    // Retained rows can live in a maintained ordered input, not necessarily in
    // a second raw-source copy. The fallible consumer must still have them.
    assert!(
        plan.states
            .iter()
            .any(|s| s.retention == Retention::AllRows)
            || plan.dataflow[0].nodes.iter().any(|n| n.state.is_some()
                && n.logical
                    .is_some_and(|id| plan.incremental.policies[0].nodes[id.0 as usize]
                        .layout
                        .columns
                        .iter()
                        .any(|c| matches!(c, crate::incremental_plan::ir::Column::Alias { .. }))))
    );
    let mut exec = Executor::new(plan);
    let events = [event(1, "observe", 1, 1, "a", true, EventStatus::Completed)];
    exec.append(&events).unwrap();
    check(&mut exec, &ir, &input(&events, "a", 1));
}

#[test]
fn rejected_append_is_atomic_and_repeated_decisions_do_not_change_state() {
    let (ir, plan) = compile(
        "LET n = SELECT COUNT() FROM observe.COMPLETED AS r REQUIRE n < 3",
        true,
    );
    let mut exec = Executor::new(plan);
    let first = event(1, "observe", 1, 1, "a", true, EventStatus::Completed);
    exec.append(std::slice::from_ref(&first)).unwrap();
    let invalid = [
        event(2, "observe", 1, 1, "a", true, EventStatus::Completed),
        event(2, "observe", 1, 1, "a", true, EventStatus::Completed),
    ];
    let work = exec.metrics.updates;
    assert!(exec.append(&invalid).is_err());
    assert_eq!(exec.metrics.updates, work);
    let inp = input(&[first], "a", 1);
    check(&mut exec, &ir, &inp);
    check(&mut exec, &ir, &inp);
    assert_eq!(
        exec.binding(0, "n", a::Demand::Value)
            .unwrap()
            .value()
            .unwrap(),
        Value::number(1)
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn generated_physical_updates_match_reference(values in prop::collection::vec((-5i64..8,-1i64..3,any::<bool>()),0..10), choice in 0usize..6) {
        let query = match choice { 0=>"SELECT DISTINCT r.args.amount",1=>"SELECT FIRST r.args.amount",2=>"SELECT SUM(r.args.amount)",3=>"SELECT ALL r.args.amount / r.args.divisor",4=>"SELECT ALL r.args.note",_=>"SELECT COUNT()" };
        let req = if matches!(choice,1|2|5) { "rows == rows" } else { "ALL(v IN rows, v == v)" };
        let (ir,plan) = compile(&format!("LET rows = {query} FROM observe.COMPLETED AS r REQUIRE {req}"),true);
        let mut exec = Executor::new(plan); let mut history = Vec::new(); check(&mut exec,&ir,&input(&history,"a",1));
        for (i,(amount,divisor,opt)) in values.into_iter().enumerate() {
            let e = event(i as u64+1,"observe",amount,divisor,"a",opt,EventStatus::Completed); exec.append(std::slice::from_ref(&e)).unwrap(); history.push(e);
            check(&mut exec,&ir,&input(&history,"a",1));
        }
    }
}
