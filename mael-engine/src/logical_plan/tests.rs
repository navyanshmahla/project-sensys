use super::ir::*;
use super::planner::build_logical_plan;
use crate::policy_ir::{
    AggregateIr, DecisionIr, ExprIr, HistoricalStatusIr, PathRootIr, RelationSourceIr,
    SelectModeIr, TemporalScopeIr,
};
use crate::{compile_mael_v2_source, LoweringContext};
use std::collections::BTreeSet;

fn context() -> LoweringContext {
    LoweringContext {
        policy_bundle_id: "logical_coverage".into(),
        version: "0.2.0".into(),
        environment_id: "test".into(),
    }
}

fn coverage_source() -> &'static str {
    r#"
MAEL 2

TOOL verify_case {
  ARGS { case_id: string customer_id: string }
  RESULT { approved: boolean amount: number }
}

TOOL approve_case {
  ARGS { case_id: string customer_id: string }
  RESULT { approved: boolean }
}

TOOL send_refund {
  ARGS { case_id: string customer_id: string amount: number currency: string note: string? }
  RESULT { refund_id: string }
}

ENV {
  limit: number
  currencies: array<string>
  timeout: duration
  opaque: any
  nothing: null
}

AGENTS { support_agent compliance_agent }

RUNTIME {
  UNMATCHED_TOOL: WARN
  MALFORMED_EVENT: BLOCK
  MISSING_VALUE: REQUIRE_HUMAN_APPROVAL
  EVALUATION_ERROR: BLOCK
}

POLICY complete_coverage {
  DESCRIPTION "Exercises the complete logical planning surface."
  WHEN send_refund.PROPOSED
  WHERE event.args.amount > 0

  LET latest =
    SELECT LATEST v
    FROM verify_case.COMPLETED AS v
    BEFORE event.step

  LET joined =
    SELECT ALL {
      case_id: v.args.case_id
      customer_id: a.args.customer_id
    }
    FROM verify_case.COMPLETED AS v WITHIN 10 STEPS
    JOIN approve_case.COMPLETED AS a WITHIN 24h ON
      a.args.case_id == v.args.case_id
    WHERE v.result.approved == TRUE
    ORDER BY v.step ASC

  LET default_scoped_join =
    SELECT ALL {
      verification: v
      approval: a
    }
    FROM verify_case.COMPLETED AS v
    JOIN approve_case.COMPLETED AS a ON
      a.args.case_id == v.args.case_id
    BEFORE event.step

  LET totals =
    SELECT ALL {
      customer_id: r.args.customer_id
      count: COUNT()
      total: SUM(r.args.amount)
      minimum: MIN(r.args.amount)
      maximum: MAX(r.args.amount)
    }
    FROM send_refund.COMPLETED AS r
    WITHIN 24h
    GROUP BY r.args.customer_id
    HAVING COUNT() > 0
    ORDER BY SUM(r.args.amount) DESC

  LET first_total =
    SELECT FIRST x
    FROM totals AS x
    ORDER BY x.total DESC

  LET distinct_customers =
    SELECT DISTINCT r.args.customer_id
    FROM send_refund.COMPLETED AS r

  LET refund_count =
    SELECT COUNT()
    FROM send_refund.COMPLETED AS r

  LET joined_copy =
    SELECT ALL x
    FROM joined AS x
    WHERE x.case_id == event.args.case_id

  LET failures =
    SELECT ALL f
    FROM send_refund.FAILED AS f

  REQUIRE latest EXISTS
  REQUIRE event.args.note NOT EXISTS OR event.args.note == NULL
  REQUIRE NOT FALSE
  REQUIRE +event.args.amount >= -1
  REQUIRE event.args.amount + 1 > 0
  REQUIRE event.args.amount - 1 < env.limit
  REQUIRE event.args.amount * 2 <= env.limit
  REQUIRE event.args.amount / 2 != 0
  REQUIRE event.args.currency IN env.currencies
  REQUIRE event.args.currency NOT IN ["BLOCKED"]
  REQUIRE event.metadata.timestamp - event.metadata.timestamp <= 15m
  REQUIRE TRUE AND (FALSE OR TRUE)
  REQUIRE ALL(x IN totals, x.total <= env.limit)
  REQUIRE ANY(x IN joined_copy, x.case_id == event.args.case_id)
  REQUIRE NONE(x IN distinct_customers, x == "blocked")
  REQUIRE { count: refund_count allowed: TRUE } != NULL

  ON PASS ALLOW
  ON FAIL BLOCK
  ON MISSING WARN
  ON ERROR REQUIRE_HUMAN_APPROVAL
}
"#
}

fn plan() -> LogicalProgramPlan {
    let ir = compile_mael_v2_source(coverage_source(), context()).unwrap();
    build_logical_plan(&ir).unwrap()
}

#[test]
fn coverage_fixture_contains_every_logical_operator() {
    let plan = plan();
    let policy = &plan.bundle.policies[0];
    let kinds = policy
        .nodes
        .iter()
        .map(|node| operator_name(&node.operator))
        .collect::<BTreeSet<_>>();

    assert_eq!(
        kinds,
        BTreeSet::from([
            "aggregate",
            "binding_ref",
            "distinct",
            "filter",
            "join",
            "limit",
            "materialize",
            "project",
            "scan",
            "sort",
            "temporal_filter",
        ])
    );

    let materialize_modes = policy
        .nodes
        .iter()
        .filter_map(|node| match node.operator {
            LogicalOperator::Materialize { mode, .. } => Some(mode),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        materialize_modes,
        BTreeSet::from([
            MaterializeMode::Scalar,
            MaterializeMode::OptionalSingle,
            MaterializeMode::Array,
        ])
    );
}

#[test]
fn coverage_fixture_preserves_catalog_statuses_and_decisions() {
    let ir = compile_mael_v2_source(coverage_source(), context()).unwrap();
    let plan = build_logical_plan(&ir).unwrap();
    assert_eq!(plan.catalog.tools, ir.tool_registry);
    assert_eq!(plan.catalog.environment, ir.environment);
    assert_eq!(plan.catalog.agents, ir.agents);
    assert_eq!(plan.runtime, ir.runtime);

    let statuses = plan.bundle.policies[0]
        .nodes
        .iter()
        .filter_map(|node| match node.operator {
            LogicalOperator::Scan { status, .. } => Some(status),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(statuses.contains(&HistoricalStatusIr::Completed));
    assert!(statuses.contains(&HistoricalStatusIr::Failed));

    let effects = &plan.bundle.policies[0].effects;
    assert_eq!(effects.on_pass, DecisionIr::Allow);
    assert_eq!(effects.on_fail, DecisionIr::Block);
    assert_eq!(effects.on_missing, DecisionIr::Warn);
    assert_eq!(effects.on_error, DecisionIr::RequireHumanApproval);
}

#[test]
fn coverage_fixture_normalizes_scopes_aggregates_and_bindings() {
    let plan = plan();
    let policy = &plan.bundle.policies[0];

    let temporal = policy
        .nodes
        .iter()
        .filter_map(|node| match &node.operator {
            LogicalOperator::TemporalFilter { scope, .. } => Some(scope),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(temporal
        .iter()
        .any(|scope| matches!(scope, LogicalTemporalScope::Before { .. })));
    assert!(temporal
        .iter()
        .any(|scope| matches!(scope, LogicalTemporalScope::WithinSteps { steps: 10 })));
    assert!(temporal.iter().any(|scope| matches!(
        scope,
        LogicalTemporalScope::WithinDuration { nanoseconds } if nanoseconds == "86400000000000"
    )));

    let default_scoped = policy
        .bindings
        .iter()
        .find(|binding| binding.name == "default_scoped_join")
        .unwrap();
    assert_eq!(
        reachable_temporal_filters(policy, default_scoped.root),
        2,
        "query default must constrain both unscoped raw streams"
    );

    let totals = policy
        .bindings
        .iter()
        .find(|binding| binding.name == "totals")
        .unwrap();
    let aggregate = reachable_nodes(policy, totals.root)
        .into_iter()
        .find_map(|id| match &policy.nodes[id.0 as usize].operator {
            LogicalOperator::Aggregate {
                group_keys,
                aggregates,
                ..
            } => Some((group_keys, aggregates)),
            _ => None,
        })
        .unwrap();
    assert_eq!(aggregate.0.len(), 1);
    assert_eq!(aggregate.1.len(), 4);
    let aggregate_functions = aggregate
        .1
        .iter()
        .map(|aggregate| aggregate.function)
        .collect::<Vec<_>>();
    for function in [
        AggregateIr::Count,
        AggregateIr::Sum,
        AggregateIr::Min,
        AggregateIr::Max,
    ] {
        assert!(aggregate_functions.contains(&function));
    }
    let grouped_sort = reachable_nodes(policy, totals.root)
        .into_iter()
        .find_map(|id| match &policy.nodes[id.0 as usize].operator {
            LogicalOperator::Sort { keys, .. } => Some(keys),
            _ => None,
        })
        .unwrap();
    assert!(grouped_sort.iter().any(|key| matches!(
        key.key,
        LogicalSortKeyKind::Expression {
            expression: LogicalExpr::GroupSlot { .. }
        }
    )));
    assert!(!grouped_sort
        .iter()
        .any(|key| matches!(key.key, LogicalSortKeyKind::Stable { .. })));

    let copy = policy
        .bindings
        .iter()
        .find(|binding| binding.name == "joined_copy")
        .unwrap();
    assert!(reachable_nodes(policy, copy.root).into_iter().any(|id| {
        matches!(
            policy.nodes[id.0 as usize].operator,
            LogicalOperator::BindingRef { .. }
        )
    }));
}

#[test]
fn coverage_fixture_preserves_all_expression_families() {
    let plan = plan();
    let policy = &plan.bundle.policies[0];
    let mut kinds = BTreeSet::new();
    for filter in &policy.trigger.filters {
        collect_expr_kinds(filter, &mut kinds);
    }
    for requirement in &policy.requirements {
        collect_expr_kinds(&requirement.expression, &mut kinds);
    }
    for node in &policy.nodes {
        collect_operator_expr_kinds(&node.operator, &mut kinds);
    }
    assert_eq!(
        kinds,
        BTreeSet::from([
            "aggregate_slot",
            "array",
            "binary",
            "collection_quantifier",
            "group_slot",
            "literal",
            "path",
            "record",
            "unary",
        ])
    );
}

#[test]
fn logical_plan_debug_json_is_deterministic() {
    let first = serde_json::to_vec_pretty(&plan()).unwrap();
    let second = serde_json::to_vec_pretty(&plan()).unwrap();
    assert_eq!(first, second);
    assert!(String::from_utf8(first)
        .unwrap()
        .contains("\"operator\": \"aggregate\""));
}

#[test]
fn logical_plan_arena_is_acyclic_and_deterministic() {
    let plan = plan();
    let policy = &plan.bundle.policies[0];
    for (index, node) in policy.nodes.iter().enumerate() {
        assert_eq!(node.id, PlanNodeId(index as u32));
        for input in operator_inputs(&node.operator) {
            assert!(input < node.id, "plan edges must point to earlier nodes");
        }
    }
    for (index, binding) in policy.bindings.iter().enumerate() {
        assert_eq!(binding.id, BindingPlanId(index as u32));
        assert!((binding.root.0 as usize) < policy.nodes.len());
    }
}

#[test]
fn malformed_direct_policy_ir_fails_closed() {
    let mut ir = compile_mael_v2_source(coverage_source(), context()).unwrap();
    ir.ir_version = 1;
    assert!(build_logical_plan(&ir)
        .unwrap_err()
        .message
        .contains("requires PolicyIR version 2"));

    let mut ir = compile_mael_v2_source(coverage_source(), context()).unwrap();
    ir.bundle.policies[0].trigger.tool = "unknown".into();
    assert!(build_logical_plan(&ir)
        .unwrap_err()
        .message
        .contains("unknown tool"));

    let mut ir = compile_mael_v2_source(coverage_source(), context()).unwrap();
    let joined_copy = ir.bundle.policies[0]
        .bindings
        .iter_mut()
        .find(|binding| binding.name == "joined_copy")
        .unwrap();
    joined_copy.query.from.source = RelationSourceIr::Binding {
        name: "future_or_missing".into(),
    };
    assert!(build_logical_plan(&ir)
        .unwrap_err()
        .message
        .contains("unknown or forward binding"));

    let mut ir = compile_mael_v2_source(coverage_source(), context()).unwrap();
    ir.bundle.policies[0].bindings[0]
        .query
        .filters
        .push(ExprIr::Aggregate {
            function: AggregateIr::Count,
            argument: None,
        });
    assert!(build_logical_plan(&ir)
        .unwrap_err()
        .message
        .contains("aggregate used outside"));

    let mut ir = compile_mael_v2_source(coverage_source(), context()).unwrap();
    ir.bundle.policies[0].bindings[0].query.from.temporal = Some(TemporalScopeIr::Before {
        anchor: ExprIr::Path {
            root: PathRootIr::Alias("v".into()),
            segments: vec!["step".into()],
        },
    });
    assert!(build_logical_plan(&ir)
        .unwrap_err()
        .message
        .contains("exactly `event.step`"));
}

#[test]
fn planner_is_exhaustive_over_select_modes() {
    let ir = compile_mael_v2_source(coverage_source(), context()).unwrap();
    let modes = ir.bundle.policies[0]
        .bindings
        .iter()
        .map(|binding| binding.query.select.mode)
        .collect::<Vec<_>>();
    for mode in [
        SelectModeIr::Scalar,
        SelectModeIr::Latest,
        SelectModeIr::First,
        SelectModeIr::All,
        SelectModeIr::Distinct,
    ] {
        assert!(modes.contains(&mode));
    }
    build_logical_plan(&ir).unwrap();
}

fn operator_name(operator: &LogicalOperator) -> &'static str {
    match operator {
        LogicalOperator::Scan { .. } => "scan",
        LogicalOperator::BindingRef { .. } => "binding_ref",
        LogicalOperator::TemporalFilter { .. } => "temporal_filter",
        LogicalOperator::Filter { .. } => "filter",
        LogicalOperator::Join { .. } => "join",
        LogicalOperator::Aggregate { .. } => "aggregate",
        LogicalOperator::Sort { .. } => "sort",
        LogicalOperator::Limit { .. } => "limit",
        LogicalOperator::Project { .. } => "project",
        LogicalOperator::Distinct { .. } => "distinct",
        LogicalOperator::Materialize { .. } => "materialize",
    }
}

fn operator_inputs(operator: &LogicalOperator) -> Vec<PlanNodeId> {
    match operator {
        LogicalOperator::Scan { .. } => Vec::new(),
        LogicalOperator::BindingRef { binding_root, .. } => vec![*binding_root],
        LogicalOperator::Join { left, right, .. } => vec![*left, *right],
        LogicalOperator::TemporalFilter { input, .. }
        | LogicalOperator::Filter { input, .. }
        | LogicalOperator::Aggregate { input, .. }
        | LogicalOperator::Sort { input, .. }
        | LogicalOperator::Limit { input, .. }
        | LogicalOperator::Project { input, .. }
        | LogicalOperator::Distinct { input }
        | LogicalOperator::Materialize { input, .. } => vec![*input],
    }
}

fn reachable_temporal_filters(policy: &LogicalPolicyPlan, root: PlanNodeId) -> usize {
    reachable_nodes(policy, root)
        .into_iter()
        .filter(|id| {
            matches!(
                policy.nodes[id.0 as usize].operator,
                LogicalOperator::TemporalFilter { .. }
            )
        })
        .count()
}

fn reachable_nodes(policy: &LogicalPolicyPlan, root: PlanNodeId) -> BTreeSet<PlanNodeId> {
    fn visit(policy: &LogicalPolicyPlan, id: PlanNodeId, out: &mut BTreeSet<PlanNodeId>) {
        if !out.insert(id) {
            return;
        }
        match &policy.nodes[id.0 as usize].operator {
            LogicalOperator::Scan { .. } | LogicalOperator::BindingRef { .. } => {}
            LogicalOperator::Join { left, right, .. } => {
                visit(policy, *left, out);
                visit(policy, *right, out);
            }
            LogicalOperator::TemporalFilter { input, .. }
            | LogicalOperator::Filter { input, .. }
            | LogicalOperator::Aggregate { input, .. }
            | LogicalOperator::Sort { input, .. }
            | LogicalOperator::Limit { input, .. }
            | LogicalOperator::Project { input, .. }
            | LogicalOperator::Distinct { input }
            | LogicalOperator::Materialize { input, .. } => visit(policy, *input, out),
        }
    }

    let mut result = BTreeSet::new();
    visit(policy, root, &mut result);
    result
}

fn collect_operator_expr_kinds(operator: &LogicalOperator, out: &mut BTreeSet<&'static str>) {
    match operator {
        LogicalOperator::TemporalFilter {
            scope: LogicalTemporalScope::Before { anchor },
            ..
        } => collect_expr_kinds(anchor, out),
        LogicalOperator::Filter { predicate, .. } | LogicalOperator::Join { predicate, .. } => {
            collect_expr_kinds(predicate, out)
        }
        LogicalOperator::Aggregate {
            group_keys,
            aggregates,
            ..
        } => {
            for key in group_keys {
                collect_expr_kinds(&key.expression, out);
            }
            for aggregate in aggregates {
                if let Some(argument) = &aggregate.argument {
                    collect_expr_kinds(argument, out);
                }
            }
        }
        LogicalOperator::Sort { keys, .. } => {
            for key in keys {
                if let LogicalSortKeyKind::Expression { expression } = &key.key {
                    collect_expr_kinds(expression, out);
                }
            }
        }
        LogicalOperator::Project { expression, .. } => collect_expr_kinds(expression, out),
        LogicalOperator::Scan { .. }
        | LogicalOperator::BindingRef { .. }
        | LogicalOperator::TemporalFilter { .. }
        | LogicalOperator::Limit { .. }
        | LogicalOperator::Distinct { .. }
        | LogicalOperator::Materialize { .. } => {}
    }
}

fn collect_expr_kinds(expression: &LogicalExpr, out: &mut BTreeSet<&'static str>) {
    match expression {
        LogicalExpr::Literal { .. } => {
            out.insert("literal");
        }
        LogicalExpr::Path { .. } => {
            out.insert("path");
        }
        LogicalExpr::Array { items } => {
            out.insert("array");
            for item in items {
                collect_expr_kinds(item, out);
            }
        }
        LogicalExpr::Record { fields } => {
            out.insert("record");
            for field in fields {
                collect_expr_kinds(&field.value, out);
            }
        }
        LogicalExpr::Unary { expression, .. } => {
            out.insert("unary");
            collect_expr_kinds(expression, out);
        }
        LogicalExpr::Binary { left, right, .. } => {
            out.insert("binary");
            collect_expr_kinds(left, out);
            collect_expr_kinds(right, out);
        }
        LogicalExpr::GroupSlot { .. } => {
            out.insert("group_slot");
        }
        LogicalExpr::AggregateSlot { .. } => {
            out.insert("aggregate_slot");
        }
        LogicalExpr::CollectionQuantifier {
            collection,
            predicate,
            ..
        } => {
            out.insert("collection_quantifier");
            collect_expr_kinds(collection, out);
            collect_expr_kinds(predicate, out);
        }
    }
}
