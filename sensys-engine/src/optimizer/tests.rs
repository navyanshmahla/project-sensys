use super::{
    analysis::analyze,
    reference::*,
    rewrite::RuleId,
    search::{optimize, OptimizerOptions, SearchMode, Termination},
};
use crate::policy_ir::*;
use crate::{
    compile_sensys_source,
    logical_plan::{ir::*, planner::build_logical_plan},
    LoweringContext,
};
use proptest::prelude::*;
use std::collections::BTreeMap;

pub(super) fn contract(body: &str) -> CompiledPolicyProgramIr {
    compile_sensys_source(&format!(r#"SENSYS 1
TOOL observe {{ ARGS {{ customer: string amount: number note: number? }} RESULT {{ ok: boolean }} }}
TOOL pay {{ ARGS {{ customer: string amount: number }} RESULT {{}} }}
ENV {{ limit: number }}
POLICY p {{ WHEN pay.PROPOSED {body} ON PASS ALLOW ON FAIL BLOCK ON MISSING WARN ON ERROR REQUIRE_HUMAN_APPROVAL }}"#), LoweringContext { policy_bundle_id: "optimizer".into(), version: "2".into(), environment_id: "test".into() }).unwrap()
}

fn event(tool: &str, step: u64, amount: i64, optional: Option<i64>) -> Event {
    let mut args = BTreeMap::from([
        ("customer".into(), Value::String("c".into())),
        ("amount".into(), Value::number(amount)),
    ]);
    if let Some(value) = optional {
        args.insert("note".into(), Value::number(value));
    }
    Event {
        tool: tool.into(),
        status: if tool == "pay" {
            EventStatus::Proposed
        } else {
            EventStatus::Completed
        },
        step,
        timestamp: (step * 1_000_000_000).into(),
        tool_call_id: format!("call_{step}"),
        payload: BTreeMap::from([
            ("args".into(), Value::Record(args)),
            (
                "result".into(),
                Value::record([("ok", Value::Boolean(true))]),
            ),
            (
                "metadata".into(),
                Value::record([
                    ("agent_id", Value::String("a".into())),
                    ("run_id", Value::String("r".into())),
                ]),
            ),
        ]),
    }
}

fn input(amounts: &[i64]) -> Input {
    Input {
        event: event("pay", amounts.len() as u64 + 1, 50, None),
        history: amounts
            .iter()
            .enumerate()
            .map(|(i, v)| event("observe", i as u64 + 1, *v, Some(*v)))
            .collect(),
        environment: Value::record([("limit", Value::number(100))]),
    }
}

fn assert_equivalent(
    ir: &CompiledPolicyProgramIr,
    input: &Input,
    options: &OptimizerOptions,
) -> super::search::OptimizationResult {
    let plan = build_logical_plan(ir).unwrap();
    let expected = evaluate_ir(ir, input);
    let logical = evaluate_plan(&plan, input);
    assert_eq!(expected, logical, "PolicyIR and logical oracle disagree");
    crate::core_ir::tests::parity::assert_parity(ir, input);
    let result = optimize(&plan, options).unwrap();
    for alternative in &result.alternatives {
        let actual = evaluate_plan(&alternative.plan, input);
        assert_eq!(actual.decision, expected.decision);
        for (a, b) in actual.policies.iter().zip(&expected.policies) {
            assert_eq!(
                (&a.policy_id, a.outcome, a.decision),
                (&b.policy_id, b.outcome, b.decision),
                "rules: {:?}",
                alternative.rules
            );
        }
    }
    result
}

#[test]
fn independent_oracles_and_optimizer_cover_modes_and_dynamic_values() {
    for body in [
        "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer REQUIRE rows EXISTS",
        "LET first = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r ORDER BY r.args.amount DESC REQUIRE first NOT EXISTS OR first < env.limit",
        "LET last = SELECT LATEST r FROM observe.COMPLETED AS r BEFORE event.step REQUIRE last EXISTS AND last.args.amount < event.args.amount",
        "LET total = SELECT SUM(r.args.amount) FROM observe.COMPLETED AS r WITHIN 3 STEPS REQUIRE total < env.limit",
        "LET rows = SELECT DISTINCT r.args.amount FROM observe.COMPLETED AS r REQUIRE ALL(x IN rows, x < env.limit)",
        "LET rows = SELECT ALL { customer: r.args.customer total: SUM(r.args.amount) } FROM observe.COMPLETED AS r GROUP BY r.args.customer HAVING COUNT() > 0 ORDER BY SUM(r.args.amount) DESC REQUIRE ALL(x IN rows, x.total < env.limit)",
        "LET rows = SELECT ALL a.args.amount FROM observe.COMPLETED AS a JOIN observe.COMPLETED AS b ON a.args.customer == b.args.customer WHERE a.args.amount > 2 REQUIRE rows EXISTS",
    ] {
        let ir = contract(body);
        for values in [vec![], vec![1], vec![3, 1, 3, 10]] {
            assert_equivalent(&ir, &input(&values), &OptimizerOptions::default());
        }
    }
}

#[test]
fn optimizer_preserves_later_errors_and_missing_values() {
    for body in [
        "LET rows = SELECT ALL 10 / r.args.amount FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
        "LET rows = SELECT ALL r.args.note FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
        "LET row = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r ORDER BY 10 / r.args.amount ASC REQUIRE row EXISTS",
    ] {
        let mut input = input(&[2, 0]);
        input.history[1] = event("observe", 2, 0, None);
        assert_equivalent(&contract(body), &input, &OptimizerOptions::default());
    }
}

#[test]
fn existence_is_lazy_and_value_demands_surface_errors() {
    // history amounts [2, 0]: `10 / amount` fails on the second row.
    let mut data = input(&[2, 0]);
    data.history[1] = event("observe", 2, 0, None);
    for (body, outcome) in [
        // Existence never evaluates projection or ordering keys.
        ("LET rows = SELECT ALL 10 / r.args.amount FROM observe.COMPLETED AS r REQUIRE rows EXISTS", Outcome::Pass),
        ("LET row = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r ORDER BY 10 / r.args.amount ASC REQUIRE row EXISTS", Outcome::Pass),
        ("LET row = SELECT LATEST r FROM observe.COMPLETED AS r REQUIRE row EXISTS", Outcome::Pass),
        // Filters decide which rows survive, so they are evaluated even for EXISTS.
        ("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE 10 / r.args.amount > 0 REQUIRE rows EXISTS", Outcome::Error),
        // Reading the value evaluates projection and ordering.
        ("LET rows = SELECT ALL 10 / r.args.amount FROM observe.COMPLETED AS r REQUIRE ANY(x IN rows, x > 0)", Outcome::Error),
        ("LET row = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r ORDER BY 10 / r.args.amount ASC REQUIRE row EXISTS AND row > 0", Outcome::Error),
        // Scalar aggregates have no row notion: EXISTS evaluates them fully.
        ("LET total = SELECT SUM(10 / r.args.amount) FROM observe.COMPLETED AS r REQUIRE total EXISTS", Outcome::Error),
    ] {
        let ir = contract(body);
        let result = assert_equivalent(&ir, &data, &OptimizerOptions::default());
        let evaluation = evaluate_ir(&ir, &data);
        assert_eq!(evaluation.policies[0].outcome, outcome, "{body}");
        for alternative in &result.alternatives {
            assert_eq!(evaluate_plan(&alternative.plan, &data).policies[0].outcome, outcome, "{body}");
        }
    }
}

#[test]
fn lazy_bindings_and_boolean_guards_preserve_failure_order() {
    let ir = contract("LET unused = SELECT SUM(1 / r.args.amount) FROM observe.COMPLETED AS r REQUIRE TRUE OR 1 / 0 > 2 REQUIRE FALSE AND 1 / 0 > 0");
    let result = assert_equivalent(&ir, &input(&[0]), &OptimizerOptions::default());
    assert!(result
        .alternatives
        .iter()
        .any(|a| a.plan.bundle.policies[0].bindings.is_empty()));
    assert!(result
        .report
        .rewrite_steps
        .iter()
        .any(|a| a.rule == RuleId::FoldConstants));
}

#[test]
fn search_is_deterministic_bounded_and_keeps_baseline() {
    let plan = build_logical_plan(&contract(
        "LET unused = SELECT COUNT() FROM observe.COMPLETED AS r REQUIRE 1 + 2 == 3",
    ))
    .unwrap();
    let options = OptimizerOptions::default();
    assert_eq!(
        serde_json::to_vec(&optimize(&plan, &options).unwrap()).unwrap(),
        serde_json::to_vec(&optimize(&plan, &options).unwrap()).unwrap()
    );
    let result = optimize(
        &plan,
        &OptimizerOptions {
            max_rule_attempts: 0,
            ..options
        },
    )
    .unwrap();
    assert!(result.report.truncated);
    assert_eq!(result.alternatives[0].plan, plan);
    assert!(result.alternatives[0].baseline);
    assert!(optimize(
        &plan,
        &OptimizerOptions {
            mode: SearchMode::Explore,
            max_alternatives: 0,
            ..OptimizerOptions::default()
        }
    )
    .is_err());
}

#[test]
fn fixed_point_yields_one_fully_simplified_plan() {
    let plan = build_logical_plan(&contract(
        "LET unused = SELECT COUNT() FROM observe.COMPLETED AS r LET rows = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r WHERE TRUE REQUIRE rows EXISTS AND 1 + 2 == 3",
    ))
    .unwrap();
    let result = optimize(&plan, &OptimizerOptions::default()).unwrap();
    assert!(!result.report.truncated);
    assert_eq!(result.report.termination, Termination::Converged);
    assert_eq!(result.alternatives.len(), 2);
    assert!(result.alternatives[0].baseline);
    let optimized = &result.alternatives[1];
    assert!(!optimized.baseline);
    assert!(optimized.rules.contains(&RuleId::DeadBindings));
    assert!(optimized.rules.contains(&RuleId::FoldConstants));
    assert_eq!(optimized.plan.bundle.policies[0].bindings.len(), 1);

    // Idempotent: the fixed point has no remaining rewrite.
    let again = optimize(&optimized.plan, &OptimizerOptions::default()).unwrap();
    assert_eq!(again.alternatives.len(), 1);
    assert!(again.report.rewrite_steps.is_empty());

    // Different rule orders need equivalent outcomes, not identical plan structure.
    let mut reversed = OptimizerOptions::default();
    reversed.rules.reverse();
    let reversed = optimize(&plan, &reversed).unwrap();
    for values in [vec![], vec![0], vec![1, 3]] {
        assert_eq!(
            evaluate_plan(&reversed.alternatives.last().unwrap().plan, &input(&values)).decision,
            evaluate_plan(&optimized.plan, &input(&values)).decision
        );
    }

    // This fixture's explored memo includes the canonical fixed point.
    let explored = optimize(
        &plan,
        &OptimizerOptions {
            mode: SearchMode::Explore,
            ..OptimizerOptions::default()
        },
    )
    .unwrap();
    assert!(explored
        .alternatives
        .iter()
        .any(|alternative| alternative.plan == optimized.plan));
}

#[test]
fn row_presence_does_not_depend_on_value_cache_or_requirement_order() {
    for mode in ["ALL", "FIRST", "LATEST", "DISTINCT"] {
        for projection in ["r.args.note", "NULL", "[]"] {
            for nonempty in [false, true] {
                let mut data = input(&[]);
                data.event.step = 2;
                if nonempty {
                    data.history.push(event("observe", 1, 1, None));
                }
                for requirements in [
                    "REQUIRE b EXISTS REQUIRE [b] EXISTS REQUIRE b EXISTS REQUIRE [b] EXISTS",
                    "REQUIRE [b] EXISTS REQUIRE b EXISTS REQUIRE [b] EXISTS REQUIRE b EXISTS",
                ] {
                    let ir = contract(&format!("LET b = SELECT {mode} {projection} FROM observe.COMPLETED AS r {requirements}"));
                    let result = evaluate_ir(&ir, &data);
                    assert_eq!(
                        result.policies[0].outcome,
                        if nonempty {
                            Outcome::Pass
                        } else {
                            Outcome::Fail
                        },
                        "{mode} {projection} {requirements}"
                    );
                    if nonempty {
                        assert_eq!(result.policies[0].binding_presence["b"], Ok(true));
                        assert_eq!(result.policies[0].binding_evaluations["b"], 2);
                    }
                    for search in [SearchMode::FixedPoint, SearchMode::Explore] {
                        assert_equivalent(
                            &ir,
                            &data,
                            &OptimizerOptions {
                                mode: search,
                                ..OptimizerOptions::default()
                            },
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn presence_reads_do_not_hide_later_demanded_errors_or_scalar_missing() {
    let data = input(&[0]);
    for mode in ["ALL", "FIRST", "LATEST", "DISTINCT"] {
        let binding =
            format!("LET b = SELECT {mode} 1 / r.args.amount FROM observe.COMPLETED AS r");
        let lazy = contract(&format!("{binding} REQUIRE b EXISTS REQUIRE b EXISTS"));
        assert_eq!(evaluate_ir(&lazy, &data).policies[0].outcome, Outcome::Pass);
        for requirements in [
            "REQUIRE b EXISTS REQUIRE [b] EXISTS",
            "REQUIRE [b] EXISTS REQUIRE b EXISTS",
        ] {
            let ir = contract(&format!("{binding} {requirements}"));
            assert_eq!(evaluate_ir(&ir, &data).policies[0].outcome, Outcome::Error);
            assert_equivalent(&ir, &data, &OptimizerOptions::default());
        }
    }
    for requirements in [
        "REQUIRE b NOT EXISTS REQUIRE [b] EXISTS",
        "REQUIRE [b] EXISTS REQUIRE b NOT EXISTS",
    ] {
        let ir = contract(&format!(
            "LET b = SELECT MIN(r.args.amount) FROM observe.COMPLETED AS r {requirements}"
        ));
        let data = input(&[]);
        let result = evaluate_ir(&ir, &data);
        assert_eq!(result.policies[0].outcome, Outcome::Pass);
        assert_eq!(result.policies[0].binding_presence["b"], Ok(false));
        assert_eq!(result.policies[0].binding_evaluations["b"], 1);
        assert_equivalent(&ir, &data, &OptimizerOptions::default());
    }
    let ir = contract("LET b = SELECT 1 / COUNT() FROM observe.COMPLETED AS r REQUIRE b EXISTS");
    assert_eq!(
        evaluate_ir(&ir, &input(&[])).policies[0].outcome,
        Outcome::Error
    );
    assert_equivalent(&ir, &input(&[]), &OptimizerOptions::default());
}

#[test]
fn backward_demand_preserves_mixed_and_scalar_value_obligations() {
    for (body, values) in [
        ("LET b = SELECT FIRST r.args.note FROM observe.COMPLETED AS r REQUIRE b EXISTS", false),
        ("LET b = SELECT FIRST r.args.note FROM observe.COMPLETED AS r REQUIRE b EXISTS REQUIRE [b] EXISTS", true),
        ("LET b = SELECT FIRST r.args.note FROM observe.COMPLETED AS r REQUIRE [b] EXISTS REQUIRE b EXISTS", true),
        ("LET b = SELECT 1 / COUNT() FROM observe.COMPLETED AS r REQUIRE b EXISTS", true),
    ] {
        let plan = build_logical_plan(&contract(body)).unwrap();
        let facts = analyze(&plan).unwrap();
        let project = plan.bundle.policies[0].nodes.iter().find(|n| matches!(n.operator, LogicalOperator::Project { .. })).unwrap();
        let fact = &facts.policies[0].nodes[project.id.0 as usize];
        assert_eq!(fact.demand.values, values);
        assert_eq!(fact.evaluation.preserve_missing || fact.evaluation.preserve_errors, values);
    }
}

#[test]
fn different_rule_orders_can_produce_distinct_equivalent_fixed_points() {
    let ir = contract("LET a = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r LET b = SELECT FIRST r.args.customer FROM observe.COMPLETED AS r REQUIRE a > 0 REQUIRE b == \"c\"");
    let plan = build_logical_plan(&ir).unwrap();
    let canonical = optimize(&plan, &OptimizerOptions::default()).unwrap();
    let mut options = OptimizerOptions::default();
    options.rules.reverse();
    let reverse = optimize(&plan, &options).unwrap();
    assert_eq!(canonical.report.termination, Termination::Converged);
    assert_eq!(reverse.report.termination, Termination::Converged);
    assert_ne!(
        canonical.alternatives.last().unwrap().plan,
        reverse.alternatives.last().unwrap().plan
    );
    for values in [vec![], vec![0], vec![3], vec![-2, 4]] {
        let data = input(&values);
        let expected = evaluate_ir(&ir, &data);
        for result in [&canonical, &reverse] {
            assert_eq!(
                evaluate_plan(&result.alternatives.last().unwrap().plan, &data).decision,
                expected.decision
            );
        }
    }
}

#[test]
fn every_admitted_candidate_reaches_physical_planning_without_cost_pruning() {
    let plan = build_logical_plan(&contract("LET rows = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r WHERE TRUE REQUIRE rows EXISTS AND 1 + 2 == 3")).unwrap();
    let options = OptimizerOptions {
        mode: SearchMode::Explore,
        rules: vec![
            RuleId::TopK,
            RuleId::RemoveTrueFilter,
            RuleId::FoldConstants,
        ],
        ..OptimizerOptions::default()
    };
    let result = optimize(&plan, &options).unwrap();
    assert!(!result.report.truncated);
    assert!(result.alternatives.len() >= 4);
    assert_eq!(result.alternatives.len(), result.report.memo_candidates);
    assert_eq!(
        result.alternatives.len(),
        result.report.applications.len() + 1
    );
    assert_eq!(result.alternatives[0].plan, plan);
    for application in &result.report.applications {
        assert!(application.from_candidate < application.to_candidate);
        let candidate = &result.alternatives[application.to_candidate];
        assert_eq!(candidate.rules.last(), Some(&application.rule));
        assert_eq!(candidate.analysis, analyze(&candidate.plan).unwrap());
        assert_eq!(
            candidate.incremental,
            super::incremental::prepare(&candidate.plan, &candidate.analysis)
        );
    }
    let bounded = optimize(
        &plan,
        &OptimizerOptions {
            max_alternatives: 2,
            ..options.clone()
        },
    )
    .unwrap();
    assert!(bounded.report.truncated);
    assert_eq!(
        bounded.report.limits_reached,
        vec![super::search::SearchLimit::Alternatives]
    );
    assert_eq!(bounded.alternatives.len(), 2);
    assert_eq!(bounded.report.memo_candidates, 2);
    for (bounded, unbounded) in bounded.alternatives.iter().zip(&result.alternatives) {
        assert_eq!(bounded.plan, unbounded.plan);
    }
    let baseline_only = optimize(
        &plan,
        &OptimizerOptions {
            max_alternatives: 1,
            ..options
        },
    )
    .unwrap();
    assert!(baseline_only.report.truncated);
    assert_eq!(baseline_only.alternatives.len(), 1);
    assert_eq!(baseline_only.alternatives[0].plan, plan);
}

#[test]
fn incremental_preparation_separates_static_clauses_from_proposed_and_environment_inputs() {
    use super::incremental::{InputClass, KeyProbe, StateCandidate};
    let plan = build_logical_plan(&contract("LET total = SELECT SUM(r.args.amount) FROM observe.COMPLETED AS r WHERE r.result.ok == TRUE AND r.args.customer == event.args.customer AND r.args.amount < env.limit WITHIN 3 STEPS REQUIRE total < event.args.amount")).unwrap();
    let result = optimize(
        &plan,
        &OptimizerOptions {
            rules: vec![],
            ..OptimizerOptions::default()
        },
    )
    .unwrap();
    let candidate = &result.alternatives[0];
    let policy = &candidate.incremental.policies[0];
    let filter = policy
        .nodes
        .iter()
        .find(|n| n.predicate_inputs.len() == 3)
        .unwrap();
    assert_eq!(
        filter.predicate_inputs,
        vec![
            InputClass::HistoryOnly,
            InputClass::HistoryAndDecision,
            InputClass::HistoryAndDecision
        ]
    );
    assert_eq!(
        filter.local_expression_inputs,
        InputClass::HistoryAndDecision
    );
    assert!(filter.local_expressions_total);
    assert_eq!(filter.equality_keys.len(), 2);
    let key = filter
        .equality_keys
        .iter()
        .find(|k| k.indexed.path == ["args", "customer"])
        .unwrap();
    assert!(matches!(
        &key.probe,
        KeyProbe::Decision {
            expression: LogicalExpr::Path {
                root: PathRootIr::Event,
                ..
            }
        }
    ));
    assert!(
        matches!(&plan.bundle.policies[0].nodes[key.indexed.source.0 as usize].operator, LogicalOperator::Scan { tool, .. } if tool == "observe")
    );
    assert!(policy.nodes.iter().any(|n| matches!(
        &n.state_candidate,
        Some(StateCandidate::TemporalBoundary {
            scope: LogicalTemporalScope::WithinSteps { steps: 3 }
        })
    )));
    assert!(policy.nodes.iter().any(|n| matches!(&n.state_candidate, Some(StateCandidate::Aggregate { slots }) if slots.iter().any(|(_, f)| *f == AggregateIr::Sum))));
    assert_eq!(
        policy.requirement_inputs,
        vec![InputClass::HistoryAndDecision]
    );
    assert!(!result.report.truncated);
}

#[test]
fn incremental_join_keys_resolve_distinct_streams_and_each_window() {
    use super::incremental::{KeyProbe, StateCandidate};
    let plan = build_logical_plan(&contract("LET rows = SELECT ALL a.args.amount FROM observe.COMPLETED AS a JOIN observe.COMPLETED AS b ON a.args.customer == b.args.customer WITHIN 15m REQUIRE rows EXISTS")).unwrap();
    let result = optimize(&plan, &OptimizerOptions::default()).unwrap();
    for candidate in &result.alternatives {
        let nodes = &candidate.incremental.policies[0].nodes;
        let join = nodes
            .iter()
            .find(|n| matches!(n.state_candidate, Some(StateCandidate::Join)))
            .unwrap();
        let key = &join.equality_keys[0];
        let KeyProbe::Stream { field } = &key.probe else {
            panic!("expected a stream join key")
        };
        assert_ne!(field.source, key.indexed.source);
        assert_eq!(field.path, key.indexed.path);
        assert_eq!(nodes.iter().filter(|n| matches!(&n.state_candidate, Some(StateCandidate::TemporalBoundary { scope: LogicalTemporalScope::WithinDuration { nanoseconds } }) if nanoseconds == "900000000000")).count(), 2);
    }
}

#[test]
fn access_keys_do_not_cross_disjunctions_or_remove_failure_obligations() {
    for predicate in [
        "r.args.customer == event.args.customer OR r.args.amount > 0",
        "NOT (r.args.customer == event.args.customer)",
    ] {
        let plan = build_logical_plan(&contract(&format!("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE {predicate} REQUIRE rows EXISTS"))).unwrap();
        let result = optimize(&plan, &OptimizerOptions::default()).unwrap();
        for candidate in &result.alternatives {
            assert!(candidate.incremental.policies[0]
                .nodes
                .iter()
                .all(|n| n.equality_keys.is_empty()));
        }
    }
    let ir = contract("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE 10 / r.args.note > 0 AND r.args.customer == event.args.customer REQUIRE rows EXISTS");
    let mut input = input(&[1]);
    input.history[0] = event("observe", 1, 1, None);
    let result = assert_equivalent(&ir, &input, &OptimizerOptions::default());
    for candidate in &result.alternatives {
        let filter = candidate.incremental.policies[0]
            .nodes
            .iter()
            .find(|n| !n.equality_keys.is_empty())
            .unwrap();
        assert!(!filter.local_expressions_total);
        assert!(!filter.subtree_total);
        assert!(candidate.incremental.obligations.contains(
            &super::incremental::MaintenanceObligation::PreserveLazyMissingAndErrorVisibility
        ));
    }
}

#[test]
fn incremental_dependencies_follow_bindings_without_treating_environment_as_constant() {
    use super::incremental::InputClass;
    let plan = build_logical_plan(&contract("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.amount < event.args.amount LET copy = SELECT ALL x FROM rows AS x WHERE x < env.limit REQUIRE env.limit > 0 REQUIRE copy EXISTS")).unwrap();
    let result = optimize(
        &plan,
        &OptimizerOptions {
            rules: vec![],
            ..OptimizerOptions::default()
        },
    )
    .unwrap();
    let prep = &result.alternatives[0].incremental.policies[0];
    assert_eq!(
        prep.requirement_inputs,
        vec![InputClass::DecisionOnly, InputClass::HistoryAndDecision]
    );
    let policy = &plan.bundle.policies[0];
    let copy_filter = policy.nodes.iter().find(|n| matches!(&n.operator, LogicalOperator::Filter { predicate: LogicalExpr::Binary { left, .. }, .. } if matches!(left.as_ref(), LogicalExpr::Path { root: PathRootIr::Alias(name), .. } if name == "x"))).unwrap();
    assert_eq!(
        prep.nodes[copy_filter.id.0 as usize].predicate_inputs,
        vec![InputClass::HistoryAndDecision]
    );
}

#[test]
fn topk_is_an_unranked_alternative_and_bounds_operator_storage() {
    // The value is demanded, so ordering runs; `EXISTS` alone would never sort.
    let ir = contract("LET first = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r ORDER BY r.args.amount DESC REQUIRE first EXISTS AND first > 0");
    let result = assert_equivalent(
        &ir,
        &input(&[1, 4, 2, 5, 3]),
        &OptimizerOptions {
            rules: vec![RuleId::TopK],
            ..OptimizerOptions::default()
        },
    );
    let improved = result.alternatives.iter().find(|a| !a.baseline).unwrap();
    assert!(improved.plan.bundle.policies[0]
        .nodes
        .iter()
        .any(|n| matches!(n.operator, LogicalOperator::TopK { count: 1, .. })));
    let (_, metrics) = evaluate_plan_with_metrics(&improved.plan, &input(&[1, 4, 2, 5, 3]));
    assert_eq!(metrics.values().next().unwrap().peak_retained_rows, 1);
    assert_eq!(result.report.termination, Termination::Converged);
}

#[test]
fn field_pruning_and_pushdown_have_positive_and_negative_cases() {
    let ir = contract(
        "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
    );
    let options = OptimizerOptions {
        rules: vec![RuleId::PruneScanFields],
        ..OptimizerOptions::default()
    };
    let result = assert_equivalent(&ir, &input(&[1, 2, 3]), &options);
    assert!(result
        .report
        .rewrite_steps
        .iter()
        .any(|r| r.rule == RuleId::PruneScanFields));
    let ir = contract("LET rows = SELECT ALL a.args.amount FROM observe.COMPLETED AS a JOIN observe.COMPLETED AS b ON a.args.customer == b.args.customer WHERE a.args.amount > 2 REQUIRE rows EXISTS");
    let options = OptimizerOptions {
        rules: vec![RuleId::PushFilterIntoJoin],
        ..OptimizerOptions::default()
    };
    let result = assert_equivalent(&ir, &input(&[1, 2, 3]), &options);
    assert!(result
        .report
        .rewrite_steps
        .iter()
        .any(|r| r.rule == RuleId::PushFilterIntoJoin));

    // Moving this filter can expose division by zero even when the join has no matches.
    let ir = contract("LET rows = SELECT ALL a.args.amount FROM observe.COMPLETED AS a JOIN observe.COMPLETED AS b ON a.args.customer != b.args.customer WHERE 10 / a.args.amount > 2 REQUIRE rows EXISTS");
    let result = assert_equivalent(&ir, &input(&[0]), &options);
    assert!(result.report.rewrite_steps.is_empty());
}

#[test]
fn existence_specialization_requires_existence_only_consumers() {
    let options = OptimizerOptions {
        rules: vec![RuleId::SpecializeExistence],
        ..OptimizerOptions::default()
    };
    // A failing projection does not block the rewrite: existence never evaluates it.
    for body in [
        "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
        "LET rows = SELECT ALL 10 / r.args.amount FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
    ] {
        let result = assert_equivalent(&contract(body), &input(&[1, 0, 3]), &options);
        assert!(result
            .report
            .rewrite_steps
            .iter()
            .any(|r| r.rule == RuleId::SpecializeExistence));
    }
    for body in [
        "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r REQUIRE rows EXISTS REQUIRE ALL(x IN rows, x < 2)",
        "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r LET copy = SELECT ALL x FROM rows AS x REQUIRE rows EXISTS REQUIRE ALL(x IN copy, x < 2)",
    ] {
        let result = assert_equivalent(&contract(body), &input(&[1,0,3]), &options);
        assert!(result.report.rewrite_steps.is_empty());
    }
}

#[test]
fn record_and_aggregate_pruning_preserve_evaluation_obligations() {
    let ir = contract("LET stats = SELECT { keep: SUM(r.args.amount) unused: COUNT() } FROM observe.COMPLETED AS r REQUIRE stats.keep > 0");
    let options = OptimizerOptions {
        rules: vec![RuleId::PruneRecordFields, RuleId::PruneAggregates],
        ..OptimizerOptions::default()
    };
    let result = assert_equivalent(&ir, &input(&[1, 2, 3]), &options);
    assert!(result
        .report
        .rewrite_steps
        .iter()
        .any(|r| r.rule == RuleId::PruneRecordFields));
    assert!(result
        .report
        .rewrite_steps
        .iter()
        .any(|r| r.rule == RuleId::PruneAggregates));
    let ir = contract("LET row = SELECT FIRST { keep: r.args.amount unused: 1 / r.args.amount } FROM observe.COMPLETED AS r REQUIRE row.keep > 0");
    let result = assert_equivalent(&ir, &input(&[0]), &options);
    assert!(result.report.rewrite_steps.is_empty());
}

#[test]
fn memo_budget_counts_operators_not_only_candidates() {
    let plan = build_logical_plan(&contract(
        "LET rows = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
    ))
    .unwrap();
    let result = optimize(
        &plan,
        &OptimizerOptions {
            mode: SearchMode::Explore,
            max_memo_expressions: 1,
            ..OptimizerOptions::default()
        },
    )
    .unwrap();
    assert!(result.report.truncated);
    assert_eq!(result.report.memo_candidates, 1);
    assert!(result.report.memo_expressions > 1); // Baseline input is retained even above budget.
    assert_eq!(result.alternatives[0].plan, plan);
}

#[test]
fn binding_specific_rewrites_do_not_mutate_shared_materialization() {
    for (body, rule) in [
        ("LET a = SELECT ALL r.args.amount FROM observe.COMPLETED AS r LET b = SELECT ALL r.args.amount FROM observe.COMPLETED AS r REQUIRE a EXISTS REQUIRE ALL(x IN b, x < 2)", RuleId::SpecializeExistence),
        ("LET a = SELECT FIRST { first: r.args.amount second: r.args.amount } FROM observe.COMPLETED AS r LET b = SELECT FIRST { first: r.args.amount second: r.args.amount } FROM observe.COMPLETED AS r REQUIRE a.first > 0 REQUIRE b.second < 2", RuleId::PruneRecordFields),
    ] {
        let mut plan = build_logical_plan(&contract(body)).unwrap();
        let policy = &mut plan.bundle.policies[0];
        policy.bindings[1].root = policy.bindings[0].root;
        analyze(&plan).unwrap();
        let input = input(&[1,3]);
        let before = evaluate_plan(&plan, &input);
        let result = optimize(&plan, &OptimizerOptions { rules: vec![rule], ..OptimizerOptions::default() }).unwrap();
        assert!(!result.report.rewrite_steps.is_empty());
        for alternative in &result.alternatives {
            let after = evaluate_plan(&alternative.plan, &input);
            assert_eq!(after.decision, before.decision, "{rule:?}");
            assert_eq!(after.policies[0].outcome, before.policies[0].outcome, "{rule:?}");
        }
    }
}

#[test]
fn analysis_rejects_bad_edges_and_unknown_references() {
    let mut plan = build_logical_plan(&contract(
        "LET rows = SELECT ALL r FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
    ))
    .unwrap();
    let root = plan.bundle.policies[0].bindings[0].root;
    if let LogicalOperator::Materialize { input, .. } =
        &mut plan.bundle.policies[0].nodes[root.0 as usize].operator
    {
        *input = root;
    }
    assert!(analyze(&plan).is_err());
    assert!(optimize(&plan, &OptimizerOptions::default()).is_err());
}

#[test]
#[ignore = "manual optimizer/reference performance smoke test"]
fn optimizer_benchmark() {
    let ir = contract("LET first = SELECT FIRST r.args.amount FROM observe.COMPLETED AS r ORDER BY r.args.amount DESC REQUIRE first > 0");
    let plan = build_logical_plan(&ir).unwrap();
    let now = std::time::Instant::now();
    let mut result = None;
    for _ in 0..20 {
        result = Some(optimize(std::hint::black_box(&plan), &OptimizerOptions::default()).unwrap());
    }
    let average = now.elapsed() / 20;
    let result = result.unwrap();
    let input = input(&(1..=2048).rev().collect::<Vec<_>>());
    let expected = evaluate_ir(&ir, &input);
    let topk_plan = &result
        .alternatives
        .iter()
        .find(|a| {
            a.plan.bundle.policies[0]
                .nodes
                .iter()
                .any(|n| matches!(n.operator, LogicalOperator::TopK { .. }))
        })
        .unwrap()
        .plan;
    let (actual, metrics) = evaluate_plan_with_metrics(topk_plan, &input);
    assert_eq!(actual.decision, expected.decision);
    let topk = metrics
        .values()
        .next()
        .expect("selected plan contains TopK");
    assert_eq!(topk.rows_examined, 2048);
    assert_eq!(topk.peak_retained_rows, 1);
    eprintln!("optimizer avg {:?}; {} candidates / {} expressions; TopK visited {} rows, retained {} row (operator-local, not full evaluator memory)", average, result.report.memo_candidates, result.report.memo_expressions, topk.rows_examined, topk.peak_retained_rows);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn generated_partial_plans_preserve_policy_outcomes(
        values in prop::collection::vec(-5i64..5, 0..8),
        attempts in 0usize..45, size in 1usize..120, reversed in any::<bool>(),
    ) {
        let ir = contract("LET unused = SELECT COUNT() FROM observe.COMPLETED AS r LET rows = SELECT FIRST r.args.note FROM observe.COMPLETED AS r WHERE TRUE REQUIRE [rows] EXISTS REQUIRE rows EXISTS AND 1 + 2 == 3");
        let mut data = input(&values);
        for event in &mut data.history {
            if let Some(Value::Record(args)) = event.payload.get_mut("args") {
                args.remove("note");
            }
        }
        let mut options = OptimizerOptions { max_rule_attempts: attempts, max_plan_expressions: size, ..OptimizerOptions::default() };
        if reversed { options.rules.reverse(); }
        let result = assert_equivalent(&ir, &data, &options);
        prop_assert!(matches!(result.report.termination, Termination::Converged | Termination::BudgetExceeded));
        prop_assert_eq!(result.report.truncated, result.report.termination == Termination::BudgetExceeded);
    }

    #[test]
    fn generated_traces_preserve_every_retained_alternative(values in prop::collection::vec(-20i64..20, 0..12), threshold in -10i64..30, reverse in any::<bool>()) {
        let body = format!("LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r WHERE r.args.amount > {threshold} ORDER BY r.args.amount {} REQUIRE rows EXISTS", if reverse { "DESC" } else { "ASC" });
        let ir = contract(&body);
        let mut options = OptimizerOptions::default();
        if reverse { options.rules.reverse(); }
        assert_equivalent(&ir, &input(&values), &options);
    }

    #[test]
    fn generated_rule_combinations_preserve_dynamic_queries(
        values in prop::collection::vec((-5i64..10, any::<bool>(), any::<bool>()), 0..9),
        proposed in -5i64..20, limit in 0i64..30, form in 0usize..6, mask in 0u16..2048,
    ) {
        let body = [
            "LET rows = SELECT ALL { value: a.args.amount other: b.args.amount } FROM observe.COMPLETED AS a JOIN observe.COMPLETED AS b ON a.args.customer == b.args.customer WHERE a.args.amount < event.args.amount REQUIRE ANY(x IN rows, x.value < env.limit)",
            "LET stats = SELECT { total: SUM(r.args.amount) unused: COUNT() } FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer WITHIN 3 STEPS REQUIRE stats.total < env.limit",
            "LET rows = SELECT ALL 10 / r.args.amount FROM observe.COMPLETED AS r REQUIRE rows EXISTS",
            "LET rows = SELECT FIRST { value: r.args.amount unused: r.args.customer } FROM observe.COMPLETED AS r ORDER BY r.args.amount DESC REQUIRE rows EXISTS AND rows.value < env.limit",
            "LET rows = SELECT ALL r.args.note FROM observe.COMPLETED AS r WHERE r.args.customer == event.args.customer REQUIRE rows EXISTS",
            "LET rows = SELECT ALL r.args.amount FROM observe.COMPLETED AS r LET copy = SELECT DISTINCT x FROM rows AS x REQUIRE copy EXISTS REQUIRE NONE(x IN copy, x >= env.limit)",
        ][form];
        let ir = contract(body);
        let amounts: Vec<_> = values.iter().map(|v|v.0).collect();
        let mut input = input(&amounts);
        input.event = event("pay", amounts.len() as u64 + 1, proposed, None);
        input.environment = Value::record([("limit",Value::number(limit))]);
        for (i, (amount, present, same_customer)) in values.iter().enumerate() {
            input.history[i] = event("observe", i as u64 + 1, *amount, present.then_some(*amount));
            if !same_customer {
                if let Value::Record(args) = input.history[i].payload.get_mut("args").unwrap() { args.insert("customer".into(), Value::String("other".into())); }
            }
        }
        let mut options = OptimizerOptions::default();
        options.rules = options.rules.into_iter().enumerate().filter_map(|(i,r)| (mask & (1 << i) != 0).then_some(r)).collect();
        assert_equivalent(&ir, &input, &options);
    }
}
