use super::{
    ir::*,
    planner::{PhysicalPlanningError, PhysicalPlanningResult, PlanningMode},
};
use crate::logical_plan::ir::*;
use crate::core_ir::plan::to_logical;
use crate::{frontend::compile_sensys_core, LoweringContext};
use proptest::prelude::*;

fn build_physical_plan(
    source: &LogicalProgramPlan,
) -> Result<PhysicalPlanningResult, PhysicalPlanningError> {
    let inc =
        crate::incremental_plan::build_incremental_plan(source).map_err(PhysicalPlanningError)?;
    super::planner::build_physical_plan(&inc)
}
fn build_with_mode(
    source: &LogicalProgramPlan,
    mode: PlanningMode,
) -> Result<PhysicalPlanningResult, PhysicalPlanningError> {
    let inc =
        crate::incremental_plan::build_incremental_plan(source).map_err(PhysicalPlanningError)?;
    super::planner::build_with_mode(&inc, mode)
}
fn validate_physical_plan(
    source: &LogicalProgramPlan,
    plan: &PhysicalProgramPlan,
    mode: PlanningMode,
) -> Result<(), PhysicalPlanningError> {
    let inc =
        crate::incremental_plan::build_incremental_plan(source).map_err(PhysicalPlanningError)?;
    super::validate::validate_physical_plan(&inc, plan, mode)
}

fn logical(body: &str) -> LogicalProgramPlan {
    let ir = compile_sensys_core(&format!(r#"SENSYS 1
TOOL observe {{ ARGS {{ customer: string amount: number note: number? }} RESULT {{ ok: boolean }} }}
TOOL pay {{ ARGS {{ customer: string amount: number }} RESULT {{}} }}
ENV {{ limit: number }}
POLICY p {{ WHEN pay.PROPOSED {body} ON PASS ALLOW ON FAIL BLOCK ON MISSING WARN ON ERROR REQUIRE_HUMAN_APPROVAL }}"#), LoweringContext { policy_bundle_id: "physical".into(), version: "2".into(), environment_id: "test".into() }).unwrap();
    to_logical(&ir).unwrap()
}

fn checked(body: &str) -> PhysicalProgramPlan {
    let source = logical(body);
    let result = build_physical_plan(&source).unwrap();
    validate_physical_plan(&source, &result.plan, PlanningMode::Standard).unwrap();
    assert_eq!(
        serde_json::to_vec(&result).unwrap(),
        serde_json::to_vec(&build_physical_plan(&source).unwrap()).unwrap()
    );
    result.plan
}

fn algorithms(plan: &PhysicalProgramPlan) -> impl Iterator<Item = &Algorithm> {
    plan.policies
        .iter()
        .flat_map(|p| &p.nodes)
        .map(|n| &n.algorithm)
}

#[test]
fn full_frontend_optimizer_pipeline_covers_every_baseline_operator() {
    use crate::optimizer::search::{optimize, OptimizerOptions};
    use std::collections::BTreeSet;
    let mut covered = BTreeSet::new();
    for body in [
        "LET rows = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r WHERE r.args.amount > 0 WITHIN 3 STEPS ORDER BY r.args.amount DESC REQUIRE rows > 0",
        "LET rows = SELECT ALL a.args.amount FROM observe.COMPLETED AS a JOIN observe.COMPLETED AS b ON a.args.customer == b.args.customer REQUIRE rows EXISTS",
        "LET rows = SELECT ALL { c: r.args.customer total: SUM(r.args.amount) } FROM observe.COMPLETED AS r GROUP BY r.args.customer HAVING COUNT() > 0 REQUIRE rows EXISTS",
        "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r LET other = SELECT DISTINCT x FROM rows AS x REQUIRE other EXISTS",
    ] {
        let original = logical(body);
        let optimized = optimize(&original, &OptimizerOptions::default()).unwrap();
        for source in [&original, &optimized.alternatives.last().unwrap().plan] {
            let baseline = build_with_mode(source, PlanningMode::Baseline).unwrap();
            validate_physical_plan(source, &baseline.plan, PlanningMode::Baseline).unwrap();
            for algorithm in algorithms(&baseline.plan) {
                covered.insert(match algorithm {
                    Algorithm::StreamScan { .. } => "scan",
                    Algorithm::BindingRead => "binding",
                    Algorithm::TemporalCheck => "temporal",
                    Algorithm::PredicateFilter => "filter",
                    Algorithm::NestedLoopJoin => "join",
                    Algorithm::RecomputeAggregate => "aggregate",
                    Algorithm::StableSort => "sort",
                    Algorithm::Limit => "limit",
                    Algorithm::BoundedTopK => "top_k",
                    Algorithm::Projection => "projection",
                    Algorithm::StableDistinct => "distinct",
                    Algorithm::LazyMaterialize => "materialize",
                    _ => panic!("baseline must not contain specialized operators"),
                });
            }
            let planned = build_physical_plan(source).unwrap();
            validate_physical_plan(source, &planned.plan, PlanningMode::Standard).unwrap();
            assert_eq!(planned.plan.source, *source);
        }
    }
    assert_eq!(
        covered,
        BTreeSet::from([
            "scan",
            "binding",
            "temporal",
            "filter",
            "join",
            "aggregate",
            "sort",
            "limit",
            "top_k",
            "projection",
            "distinct",
            "materialize"
        ])
    );
}

#[test]
fn composite_keys_and_environment_probes_stay_at_decision_time() {
    let plan = checked("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE event.args.customer == r.args.customer AND r.args.amount == env.limit REQUIRE rows EXISTS");
    let node = plan.policies[0]
        .nodes
        .iter()
        .find(|n| matches!(n.algorithm, Algorithm::HashLookup { .. }))
        .unwrap();
    let Algorithm::HashLookup { state, probes, .. } = &node.algorithm else {
        unreachable!()
    };
    let StateLayout::HashRows { keys } = &plan.states[state.0 as usize].layout else {
        unreachable!()
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].ty, crate::core_ir::ir::TypeIr::String);
    assert_eq!(keys[1].ty, crate::core_ir::ir::TypeIr::Number);
    assert!(matches!(
        &probes[1],
        LogicalExpr::Path {
            root: crate::logical_plan::ir::PathRootIr::Environment,
            ..
        }
    ));
    assert!(plan.states[state.0 as usize].append_filters.is_empty());
}

#[test]
fn timestamps_are_indexed_and_bounded_windows_expire_rows() {
    let plan = checked("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WITHIN 15m REQUIRE rows EXISTS");
    let state = &plan.states[0];
    assert!(
        matches!(&state.layout, StateLayout::OrderedRows { key } if key.ty == crate::core_ir::ir::TypeIr::Timestamp)
    );
    assert_eq!(
        state.retention,
        Retention::Window {
            steps: None,
            nanoseconds: Some(900_000_000_000)
        }
    );
    assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::TemporalRange { scope: LogicalTemporalScope::WithinDuration { nanoseconds }, .. } if nanoseconds == "900000000000")));
    assert_eq!(
        plan.append[0].updates[0].action,
        AppendAction::InsertOrderedRow
    );
}

#[test]
fn policies_and_shared_consumers_cannot_overwrite_each_others_state() {
    let mut source = logical("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer REQUIRE rows EXISTS");
    let mut other = source.bundle.policies[0].clone();
    other.policy_id = "second".into();
    source.bundle.policies.push(other);
    let result = build_physical_plan(&source).unwrap();
    assert_eq!(result.plan.states.len(), 2);
    assert_eq!(result.plan.append.len(), 1);
    assert_eq!(result.plan.append[0].updates.len(), 2);
    assert_eq!(result.plan.states[0].policy_index, 0);
    assert_eq!(result.plan.states[1].policy_index, 1);
    let mut bad = result.plan;
    let reader = bad.policies[1]
        .nodes
        .iter_mut()
        .find(|n| n.algorithm.state().is_some())
        .unwrap();
    reader.algorithm.remap_state(StateId(0));
    assert!(validate_physical_plan(&source, &bad, PlanningMode::Standard).is_err());
}

#[test]
fn malformed_input_is_rejected_before_any_physical_state_is_built() {
    let mut source =
        logical("LET rows = SELECT ALL r FROM observe.COMPLETED AS r REQUIRE rows EXISTS");
    source.bundle.policies[0].nodes[0].id = PlanNodeId(99);
    assert!(build_physical_plan(&source).is_err());
}

#[test]
fn plans_parameterized_lookup_with_residual_and_no_raw_scan_copy() {
    let plan = checked("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer AND r.args.amount < env.limit WITHIN 3 STEPS REQUIRE rows EXISTS");
    assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::HashLookup { probes, scopes, .. } if probes.len() == 1 && scopes.len() == 1)));
    assert!(!algorithms(&plan).any(|a| matches!(a, Algorithm::StreamScan { .. })));
    assert_eq!(plan.states.len(), 1);
    assert!(matches!(
        plan.states[0].layout,
        StateLayout::HashRows { .. }
    ));
    assert_eq!(
        plan.states[0].retention,
        Retention::Window {
            steps: Some(3),
            nanoseconds: None
        }
    );
    assert_eq!(
        plan.append[0].updates[0].action,
        AppendAction::InsertHashRow
    );
    assert!(plan.contract.decisions_use_latest_history);
}

#[test]
fn unsafe_or_optional_keys_and_disjunctions_keep_filters() {
    for predicate in [
        "r.args.note == event.args.amount",
        "r.args.customer == event.args.customer OR r.args.amount > 0",
        "1 / r.args.amount > 0 AND r.args.customer == event.args.customer",
        "r.args.amount > event.args.amount",
    ] {
        let plan = checked(&format!("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE {predicate} REQUIRE rows EXISTS"));
        assert!(!algorithms(&plan).any(|a| matches!(a, Algorithm::HashLookup { .. })));
        assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::PredicateFilter)));
    }
}

#[test]
fn prefix_aggregates_emit_only_accumulators_and_append_rules() {
    let plan = checked("LET totals = SELECT { n: COUNT() sum: SUM(r.args.amount) low: MIN(r.args.amount) high: MAX(r.args.amount) } FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer AND r.result.ok == TRUE REQUIRE totals.sum <= env.limit");
    assert!(algorithms(&plan)
        .any(|a| matches!(a, Algorithm::MaintainedAggregate { probes, .. } if probes.len() == 1)));
    assert_eq!(plan.states.len(), 1);
    let state = &plan.states[0];
    assert!(
        matches!(&state.layout, StateLayout::Aggregates { partition, accumulators, .. } if partition.len() == 1 && accumulators.len() == 4)
    );
    assert_eq!(state.append_filters.len(), 1);
    assert_eq!(state.retention, Retention::SummaryPerKey);
    assert_eq!(
        plan.append[0].updates[0].action,
        AppendAction::AccumulateCountSumMinMax
    );
}

#[test]
fn window_and_dynamic_aggregate_inputs_do_not_become_incorrect_totals() {
    for (suffix, steps) in [("WITHIN 24h", None), ("WITHIN 3 STEPS", Some(3))] {
        let plan = checked(&format!("LET total = SELECT SUM(r.args.amount) FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer {suffix} REQUIRE total < env.limit"));
        assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::MaintainedAggregate { .. })));
        assert!(matches!(
            &plan.states[0].layout,
            StateLayout::WindowedAggregates { scope, partition, .. }
                if partition.len() == 1 && match scope {
                    LogicalTemporalScope::WithinSteps { steps: s } => Some(*s) == steps,
                    LogicalTemporalScope::WithinDuration { .. } => steps.is_none(),
                    LogicalTemporalScope::Before { .. } => false,
                }
        ));
        assert_eq!(plan.states[0].retention, Retention::SummaryPerKey);
        assert_eq!(
            plan.append[0].updates[0].action,
            AppendAction::AccumulateWindowed
        );
    }
    for suffix in [
        "WHERE r.args.amount > event.args.amount",
        "WHERE r.args.amount < env.limit",
    ] {
        let plan = checked(&format!("LET total = SELECT SUM(r.args.amount) FROM observe.COMPLETED AS r {suffix} REQUIRE total < env.limit"));
        assert!(!algorithms(&plan).any(|a| matches!(a, Algorithm::MaintainedAggregate { .. })));
        assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::RecomputeAggregate)));
    }
    let plan = checked(
        "LET total = SELECT SUM(r.args.note) FROM observe.COMPLETED AS r REQUIRE total < env.limit",
    );
    assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::RecomputeAggregate)));
}

#[test]
fn grouped_aggregates_and_latest_have_explicit_state() {
    let plan = checked("LET rows = SELECT ALL { c: r.args.customer total: SUM(r.args.amount) } FROM observe.COMPLETED AS r GROUP BY r.args.customer HAVING COUNT() > 0 REQUIRE ALL(x IN rows, x.total < env.limit)");
    assert!(plan
        .states
        .iter()
        .any(|s| matches!(&s.layout, StateLayout::Aggregates { groups, .. } if groups.len() == 1)));
    assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::PredicateFilter)));
    let plan = checked("LET row = SELECT LATEST r FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer REQUIRE row EXISTS");
    assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::LatestLookup { .. })));
    assert_eq!(plan.states.len(), 1);
    assert_eq!(
        plan.append[0].updates[0].action,
        AppendAction::ReplaceLatestRow
    );
    let window = checked(
        "LET row = SELECT LATEST r FROM observe.COMPLETED AS r WITHIN 3 STEPS REQUIRE row EXISTS",
    );
    assert!(!algorithms(&window).any(|a| matches!(a, Algorithm::LatestLookup { .. })));
}

#[test]
fn joins_preserve_residual_predicates_and_use_correct_right_stream() {
    let plan = checked("LET rows = SELECT ALL a.args.amount FROM observe.COMPLETED AS a JOIN observe.COMPLETED AS b ON a.args.customer == b.args.customer AND b.args.amount > event.args.amount WITHIN 15m REQUIRE rows EXISTS");
    let node = plan.policies[0]
        .nodes
        .iter()
        .find(|n| matches!(n.algorithm, Algorithm::IndexedJoin { .. }))
        .unwrap();
    assert_eq!(node.inputs.len(), 1);
    let Algorithm::IndexedJoin {
        state,
        probes,
        right_scopes,
    } = &node.algorithm
    else {
        unreachable!()
    };
    assert_eq!(plan.states[state.0 as usize].alias, "b");
    assert_eq!(probes.len(), 1);
    assert_eq!(right_scopes.len(), 1);
    let fallback = checked("LET rows = SELECT ALL a.args.amount FROM observe.COMPLETED AS a JOIN observe.COMPLETED AS b ON a.args.amount > b.args.amount REQUIRE rows EXISTS");
    assert!(algorithms(&fallback).any(|a| matches!(a, Algorithm::NestedLoopJoin)));
}

#[test]
fn unused_bindings_do_not_allocate_state_and_shared_reads_remain_available() {
    let plan = checked("LET unused = SELECT ALL r FROM observe.COMPLETED AS r REQUIRE TRUE");
    assert!(plan.states.is_empty());
    assert!(plan.append.is_empty());
    let plan = checked("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r LET copy = SELECT DISTINCT x FROM rows AS x REQUIRE rows EXISTS REQUIRE ALL(x IN copy, x > 0)");
    assert_eq!(plan.policies[0].roots.len(), 2);
    assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::BindingRead)));
    assert!(algorithms(&plan).any(|a| matches!(a, Algorithm::StableDistinct)));
    assert!(!plan.states.is_empty());
}

#[test]
fn physical_validator_rejects_contract_state_edge_and_append_tampering() {
    let source = logical("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer REQUIRE rows EXISTS");
    let good = build_physical_plan(&source).unwrap().plan;
    let mut cases = vec![];
    let mut bad = good.clone();
    bad.contract.decisions_use_latest_history = false;
    cases.push(bad);
    let mut bad = good.clone();
    bad.append.clear();
    cases.push(bad);
    let mut bad = good.clone();
    bad.states[0].tool = "pay".into();
    cases.push(bad);
    let mut bad = good.clone();
    bad.states[0].event_fields = Some(vec![]);
    cases.push(bad);
    let mut bad = good.clone();
    bad.policies[0].nodes[0].inputs.push(PlanNodeId(u32::MAX));
    cases.push(bad);
    let mut bad = good.clone();
    bad.states[0].consumers.clear();
    cases.push(bad);
    let mut bad = good.clone();
    bad.policies[0].roots.clear();
    cases.push(bad);
    let mut bad = good.clone();
    bad.source.bundle.policies[0].effects.on_fail = crate::core_ir::ir::DecisionIr::Allow;
    cases.push(bad);
    for bad in cases {
        assert!(validate_physical_plan(&source, &bad, PlanningMode::Standard).is_err());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn generated_queries_have_deterministic_valid_baseline_and_standard_plans(n in 0u64..100, kind in 0usize..5) {
        let body = match kind {
            0 => format!("LET x = SELECT COUNT() FROM observe.COMPLETED AS r WITHIN {n} STEPS REQUIRE x < 20"),
            1 => format!("LET x = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.amount > {n} REQUIRE x EXISTS"),
            2 => "LET x = SELECT SUM(r.args.amount) FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer REQUIRE x < env.limit".into(),
            3 => "LET x = SELECT FIRST 1 / r.args.amount FROM observe.COMPLETED AS r REQUIRE x EXISTS".into(),
            _ => "LET x = SELECT LATEST r FROM observe.COMPLETED AS r REQUIRE x EXISTS".into(),
        };
        let source = logical(&body);
        for mode in [PlanningMode::Baseline, PlanningMode::Standard] {
            let result = build_with_mode(&source, mode).unwrap();
            validate_physical_plan(&source, &result.plan, mode).unwrap();
            prop_assert_eq!(result.plan.source, source.clone());
        }
    }
}
