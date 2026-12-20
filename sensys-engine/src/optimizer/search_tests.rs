use super::*;
use crate::logical_plan::{ir::LogicalExpr, planner::build_logical_plan};
use crate::optimizer::tests::contract;
use crate::core_ir::ir::{BinaryOpIr, LiteralIr};

fn plan() -> LogicalProgramPlan {
    build_logical_plan(&contract("REQUIRE 1 + 2 == 3")).unwrap()
}

fn baseline(plan: &LogicalProgramPlan) -> PlanAlternative {
    let analysis = analyze(plan).unwrap();
    PlanAlternative {
        plan: plan.clone(),
        incremental: prepare(plan, &analysis),
        analysis,
        rules: vec![],
        baseline: true,
    }
}

#[test]
fn attempt_limits_distinguish_incomplete_from_exact_convergence() {
    let plan = plan();
    let options = OptimizerOptions {
        rules: vec![RuleId::FoldConstants],
        ..OptimizerOptions::default()
    };
    let complete = optimize(&plan, &options).unwrap();
    assert_eq!(complete.report.termination, Termination::Converged);
    assert!(!complete.report.truncated);
    assert!(complete.report.applications.is_empty());
    assert_eq!(complete.report.rewrite_steps.len(), 1);
    assert_eq!(complete.report.rewrite_steps[0].ordinal, 0);
    for budget in 0..=complete.report.attempts {
        let result = optimize(
            &plan,
            &OptimizerOptions {
                max_rule_attempts: budget,
                ..options.clone()
            },
        )
        .unwrap();
        assert_eq!(result.report.attempts, budget);
        assert_eq!(
            result.report.termination,
            if budget == complete.report.attempts {
                Termination::Converged
            } else {
                Termination::BudgetExceeded
            }
        );
        assert_eq!(result.report.truncated, budget != complete.report.attempts);
        if budget == 0 {
            assert_eq!(result.alternatives.len(), 1);
            assert_eq!(result.alternatives[0].plan, plan);
        }
        for candidate in result.alternatives {
            analyze(&candidate.plan).unwrap();
        }
    }
}

#[test]
fn fixed_point_size_budget_is_per_plan_and_exploration_limits_are_inactive() {
    let plan = plan();
    let size = expression_count(&plan);
    let options = OptimizerOptions {
        max_alternatives: 0,
        max_memo_expressions: 0,
        max_plan_expressions: size,
        ..OptimizerOptions::default()
    };
    let result = optimize(&plan, &options).unwrap();
    assert_eq!(result.report.termination, Termination::Converged);
    assert_eq!(result.alternatives.len(), 2);
    let result = optimize(
        &plan,
        &OptimizerOptions {
            max_plan_expressions: size - 1,
            ..options
        },
    )
    .unwrap();
    assert_eq!(result.report.termination, Termination::BudgetExceeded);
    assert_eq!(
        result.report.limits_reached,
        vec![SearchLimit::PlanExpressions]
    );
    assert_eq!(result.report.attempts, 0);
    assert_eq!(result.alternatives[0].plan, plan);
    assert!(optimize(
        &plan,
        &OptimizerOptions {
            max_plan_expressions: 0,
            ..OptimizerOptions::default()
        }
    )
    .is_err());
}

#[test]
fn growing_rewrite_returns_last_accepted_plan() {
    let plan = plan();
    let options = OptimizerOptions {
        max_plan_expressions: expression_count(&plan) + 2,
        rules: vec![RuleId::FoldConstants],
        ..OptimizerOptions::default()
    };
    let result = fixed_point(baseline(&plan), &options, |plan, _| {
        let mut next = plan.clone();
        let requirement = &mut next.bundle.policies[0].requirements[0].expression;
        *requirement = LogicalExpr::Binary {
            op: BinaryOpIr::And,
            left: Box::new(requirement.clone()),
            right: Box::new(LogicalExpr::Literal {
                value: LiteralIr::Boolean(true),
            }),
        };
        Ok(Some(next))
    })
    .unwrap();
    assert_eq!(result.report.termination, Termination::BudgetExceeded);
    assert_eq!(
        result.report.limits_reached,
        vec![SearchLimit::PlanExpressions]
    );
    assert_eq!(result.report.attempts, 2);
    assert_eq!(result.report.rewrite_steps.len(), 1);
    assert_eq!(
        expression_count(&result.alternatives.last().unwrap().plan),
        options.max_plan_expressions
    );
}

#[test]
fn cycles_stop_but_noop_rewrites_converge() {
    let first = build_logical_plan(&contract("REQUIRE TRUE")).unwrap();
    let second = build_logical_plan(&contract("REQUIRE NOT FALSE")).unwrap();
    let options = OptimizerOptions {
        rules: vec![RuleId::FoldConstants],
        ..OptimizerOptions::default()
    };
    let result = fixed_point(baseline(&first), &options, |plan, _| {
        Ok(Some(if *plan == first {
            second.clone()
        } else {
            first.clone()
        }))
    })
    .unwrap();
    assert_eq!(result.report.termination, Termination::CycleDetected);
    assert!(result.report.truncated);
    assert!(result.report.limits_reached.is_empty());
    assert_eq!(result.report.rewrite_steps.len(), 2);
    assert!(result.report.applications.is_empty());
    assert_eq!(result.alternatives.last().unwrap().plan, first);
    let result = fixed_point(baseline(&first), &options, |p, _| Ok(Some(p.clone()))).unwrap();
    assert_eq!(result.report.termination, Termination::Converged);
    assert_eq!(result.report.attempts, 1);
}

#[test]
fn same_plan_at_different_rule_positions_is_not_a_cycle() {
    let first = build_logical_plan(&contract("REQUIRE TRUE")).unwrap();
    let second = build_logical_plan(&contract("REQUIRE NOT FALSE")).unwrap();
    let third = build_logical_plan(&contract("REQUIRE 1 == 1")).unwrap();
    let options = OptimizerOptions {
        rules: vec![
            RuleId::FoldConstants,
            RuleId::DeadBindings,
            RuleId::RemoveTrueFilter,
        ],
        ..OptimizerOptions::default()
    };
    let result = fixed_point(baseline(&first), &options, |p, r| {
        Ok(match r {
            RuleId::FoldConstants if *p == first => Some(second.clone()),
            RuleId::DeadBindings if *p == second => Some(first.clone()),
            RuleId::RemoveTrueFilter if *p == first => Some(third.clone()),
            _ => None,
        })
    })
    .unwrap();
    assert_eq!(result.report.termination, Termination::Converged);
    assert_eq!(result.alternatives.last().unwrap().plan, third);
}

#[test]
fn invalid_inputs_and_invalid_rewrites_are_errors_even_with_limits() {
    let mut invalid = plan();
    invalid.plan_version = 0;
    assert!(optimize(
        &invalid,
        &OptimizerOptions {
            max_rule_attempts: 0,
            max_plan_expressions: 1,
            ..OptimizerOptions::default()
        }
    )
    .is_err());
    assert!(
        fixed_point(baseline(&plan()), &OptimizerOptions::default(), |_, _| Ok(
            Some(invalid.clone())
        ))
        .is_err()
    );
}

#[test]
fn exploration_reports_complete_and_budget_exits_without_fixed_point_claims() {
    let plan = plan();
    let options = OptimizerOptions {
        mode: SearchMode::Explore,
        max_plan_expressions: 0,
        rules: vec![RuleId::FoldConstants],
        ..OptimizerOptions::default()
    };
    let result = optimize(&plan, &options).unwrap();
    assert_eq!(result.report.termination, Termination::ExplorationComplete);
    assert!(result.report.rewrite_steps.is_empty());
    for (options, limit) in [
        (
            OptimizerOptions {
                max_rule_attempts: 0,
                ..options.clone()
            },
            SearchLimit::RuleAttempts,
        ),
        (
            OptimizerOptions {
                max_memo_expressions: 1,
                ..options.clone()
            },
            SearchLimit::MemoExpressions,
        ),
        (
            OptimizerOptions {
                max_alternatives: 1,
                ..options
            },
            SearchLimit::Alternatives,
        ),
    ] {
        let result = optimize(&plan, &options).unwrap();
        assert_eq!(result.report.termination, Termination::BudgetExceeded);
        assert_eq!(result.report.limits_reached, vec![limit]);
        assert_eq!(result.alternatives[0].plan, plan);
    }
}
