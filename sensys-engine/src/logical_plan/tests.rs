use super::ir::*;
use super::planner::build_logical_plan;
use crate::core_ir::ir::{BinaryOpIr, CollectionQuantifierIr, DecisionIr, LiteralIr, OrderDirectionIr, TypeIr};
use crate::logical_plan::ir::{AggregateIr, HistoricalStatusIr, PathRootIr, StableKeyIr};
use crate::policy_ir::{CompiledPolicyProgramIr, ExprIr, OrderKeyIr, QueryIr, RecordFieldIr, RelationSourceIr, SelectModeIr, TemporalScopeIr};
use crate::policy_ir::POLICY_IR_VERSION;
use crate::{compile_sensys_source, LoweringContext};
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
SENSYS 1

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
    let ir = compile_sensys_source(coverage_source(), context()).unwrap();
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
    let ir = compile_sensys_source(coverage_source(), context()).unwrap();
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
    let mut ir = compile_sensys_source(coverage_source(), context()).unwrap();
    ir.ir_version = POLICY_IR_VERSION + 1;
    assert!(build_logical_plan(&ir)
        .unwrap_err()
        .message
        .contains("requires PolicyIR version 1"));

    let mut ir = compile_sensys_source(coverage_source(), context()).unwrap();
    ir.bundle.policies[0].trigger.tool = "unknown".into();
    assert!(build_logical_plan(&ir)
        .unwrap_err()
        .message
        .contains("unknown tool"));

    let mut ir = compile_sensys_source(coverage_source(), context()).unwrap();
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

    let mut ir = compile_sensys_source(coverage_source(), context()).unwrap();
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

    let mut ir = compile_sensys_source(coverage_source(), context()).unwrap();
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
    let ir = compile_sensys_source(coverage_source(), context()).unwrap();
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

fn fixture_ir() -> CompiledPolicyProgramIr {
    compile_sensys_source(coverage_source(), context()).unwrap()
}

fn query_mut<'a>(ir: &'a mut CompiledPolicyProgramIr, name: &str) -> &'a mut QueryIr {
    &mut ir.bundle.policies[0]
        .bindings
        .iter_mut()
        .find(|binding| binding.name == name)
        .unwrap()
        .query
}

fn path(root: PathRootIr, segments: &[&str]) -> ExprIr {
    ExprIr::Path {
        root,
        segments: segments.iter().map(|segment| (*segment).into()).collect(),
    }
}

fn boolean(value: bool) -> ExprIr {
    ExprIr::Literal {
        value: LiteralIr::Boolean(value),
    }
}

fn count() -> ExprIr {
    ExprIr::Aggregate {
        function: AggregateIr::Count,
        argument: None,
    }
}

fn quantifier(variable: &str, collection: ExprIr, predicate: ExprIr) -> ExprIr {
    ExprIr::CollectionQuantifier {
        quantifier: CollectionQuantifierIr::All,
        variable: variable.into(),
        collection: Box::new(collection),
        predicate: Box::new(predicate),
    }
}

fn assert_plan_error(ir: &CompiledPolicyProgramIr, binding: Option<&str>, message: &str) {
    let error = build_logical_plan(ir).unwrap_err();
    assert_eq!(error.policy_id.as_deref(), Some("complete_coverage"));
    assert_eq!(error.binding.as_deref(), binding);
    assert!(
        error.message.contains(message),
        "expected {message:?}, got {error}"
    );
}

#[test]
fn post_aggregate_row_paths_must_resolve_to_group_slots() {
    for binding in ["totals", "refund_count"] {
        for stage in ["select", "having", "order"] {
            let mut ir = fixture_ir();
            let query = query_mut(&mut ir, binding);
            let free = path(PathRootIr::Alias("r".into()), &["args", "amount"]);
            match stage {
                "select" => {
                    query.select.value = ExprIr::Record {
                        fields: vec![
                            RecordFieldIr {
                                name: "count".into(),
                                value: count(),
                            },
                            RecordFieldIr {
                                name: "free".into(),
                                value: free,
                            },
                        ],
                    }
                }
                "having" => {
                    query.having = Some(ExprIr::Binary {
                        op: BinaryOpIr::Eq,
                        left: Box::new(free.clone()),
                        right: Box::new(free),
                    })
                }
                "order" => {
                    query.order_by = vec![OrderKeyIr {
                        expr: free,
                        direction: OrderDirectionIr::Asc,
                    }]
                }
                _ => unreachable!(),
            }
            assert_plan_error(&ir, Some(binding), "post-aggregate alias");
        }
    }
}

#[test]
fn grouped_first_uses_group_slots_without_raw_tie_breakers() {
    let mut ir = fixture_ir();
    let binding = ir.bundle.policies[0]
        .bindings
        .iter_mut()
        .find(|binding| binding.name == "totals")
        .unwrap();
    binding.query.select.mode = SelectModeIr::First;
    if let TypeIr::Array { items } = &binding.result_type {
        binding.result_type = TypeIr::Optional {
            inner: items.clone(),
        };
    }
    binding.query.stable_tie_breakers.clear();
    let group = binding.query.group_by[0].clone();
    binding
        .query
        .group_by
        .push(path(PathRootIr::Alias("r".into()), &["args", "currency"]));
    binding.query.order_by = vec![OrderKeyIr {
        expr: group,
        direction: OrderDirectionIr::Desc,
    }];
    // Later bindings expect totals to be an array; only plan through this binding.
    ir.bundle.policies[0].bindings.truncate(4);
    ir.bundle.policies[0].requirements.clear();
    let plan = build_logical_plan(&ir).unwrap();
    let policy = &plan.bundle.policies[0];
    let nodes = reachable_nodes(policy, policy.bindings[3].root);
    let keys = nodes
        .iter()
        .find_map(|id| match &policy.nodes[id.0 as usize].operator {
            LogicalOperator::Sort { keys, .. } => Some(keys),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        keys,
        &vec![
            LogicalSortKey {
                key: LogicalSortKeyKind::Expression {
                    expression: LogicalExpr::GroupSlot {
                        slot: GroupSlotId(0)
                    }
                },
                direction: OrderDirectionIr::Desc,
            },
            LogicalSortKey {
                key: LogicalSortKeyKind::Expression {
                    expression: LogicalExpr::GroupSlot {
                        slot: GroupSlotId(1)
                    }
                },
                direction: OrderDirectionIr::Asc,
            },
        ]
    );
    assert!(nodes.iter().any(|id| matches!(
        policy.nodes[id.0 as usize].operator,
        LogicalOperator::Limit { count: 1, .. }
    )));
}

#[test]
fn aggregation_without_raw_tie_breakers_has_deterministic_cardinality() {
    for grouped in [false, true] {
        let mut ir = fixture_ir();
        let name = if grouped { "totals" } else { "refund_count" };
        let query = query_mut(&mut ir, name);
        query.stable_tie_breakers.clear();
        query.order_by.clear();
        if grouped {
            query.select.value = query.group_by[0].clone();
            query.having = None;
        }
        let plan = build_logical_plan(&ir).unwrap();
        let policy = &plan.bundle.policies[0];
        let binding = policy
            .bindings
            .iter()
            .find(|binding| binding.name == name)
            .unwrap();
        let nodes = reachable_nodes(policy, binding.root);
        let keys = nodes
            .iter()
            .find_map(|id| match &policy.nodes[id.0 as usize].operator {
                LogicalOperator::Sort { keys, .. } => Some(keys),
                _ => None,
            });
        if grouped {
            assert_eq!(
                keys.unwrap(),
                &vec![LogicalSortKey {
                    key: LogicalSortKeyKind::Expression {
                        expression: LogicalExpr::GroupSlot {
                            slot: GroupSlotId(0)
                        },
                    },
                    direction: OrderDirectionIr::Asc,
                }]
            );
        } else {
            assert!(keys.is_none(), "global aggregates have only one row");
        }
    }
}

#[test]
fn compound_group_keys_and_query_constants_survive_aggregation() {
    let mut ir = fixture_ir();
    let query = query_mut(&mut ir, "totals");
    let group = ExprIr::Binary {
        op: BinaryOpIr::Add,
        left: Box::new(path(PathRootIr::Alias("r".into()), &["args", "amount"])),
        right: Box::new(path(PathRootIr::Environment, &["limit"])),
    };
    query.group_by = vec![group.clone()];
    query.select.value = ExprIr::Array {
        items: vec![
            group,
            count(),
            path(PathRootIr::Event, &["step"]),
            path(PathRootIr::Binding("latest".into()), &["step"]),
            quantifier(
                "item",
                path(PathRootIr::Environment, &["currencies"]),
                ExprIr::Binary {
                    op: BinaryOpIr::Eq,
                    left: Box::new(path(PathRootIr::Variable("item".into()), &[])),
                    right: Box::new(path(PathRootIr::Variable("item".into()), &[])),
                },
            ),
        ],
    };
    let plan = build_logical_plan(&ir).unwrap();
    let policy = &plan.bundle.policies[0];
    assert!(reachable_nodes(policy, policy.bindings[3].root)
        .iter()
        .any(|id| {
            matches!(&policy.nodes[id.0 as usize].operator,
            LogicalOperator::Project { expression: LogicalExpr::Array { items }, .. }
            if matches!(items[0], LogicalExpr::GroupSlot { slot: GroupSlotId(0) }))
        }));

    // Grouping a compound expression does not make each component a group key.
    query_mut(&mut ir, "totals").select.value =
        path(PathRootIr::Alias("r".into()), &["args", "amount"]);
    assert_plan_error(&ir, Some("totals"), "post-aggregate alias");
}

#[test]
fn expression_names_are_validated_at_every_query_stage() {
    for stage in [
        "join", "where", "group", "select", "having", "order", "argument",
    ] {
        for root in [
            PathRootIr::Alias("missing".into()),
            PathRootIr::Binding("future".into()),
        ] {
            let mut ir = fixture_ir();
            let query = query_mut(&mut ir, "joined");
            let expression = path(root.clone(), &[]);
            match stage {
                "join" => query.joins[0].on = expression,
                "where" => query.filters = vec![expression],
                "group" => query.group_by = vec![expression],
                "select" => query.select.value = expression,
                "having" => {
                    query.group_by = vec![path(PathRootIr::Alias("v".into()), &["step"])];
                    query.having = Some(expression);
                }
                "order" => query.order_by[0].expr = expression,
                "argument" => {
                    query.select.mode = SelectModeIr::Scalar;
                    query.select.value = ExprIr::Aggregate {
                        function: AggregateIr::Sum,
                        argument: Some(Box::new(expression)),
                    };
                }
                _ => unreachable!(),
            }
            let expected = if matches!(root, PathRootIr::Alias(_)) {
                "out-of-scope alias"
            } else {
                "unknown or forward binding"
            };
            assert_plan_error(&ir, Some("joined"), expected);
        }
    }
}

#[test]
fn trigger_requirement_and_join_scopes_do_not_leak_names() {
    for root in [
        PathRootIr::Binding("latest".into()),
        PathRootIr::Alias("v".into()),
    ] {
        let mut ir = fixture_ir();
        ir.bundle.policies[0].trigger.filters = vec![path(root, &[])];
        assert_plan_error(&ir, None, "unknown");
    }
    for root in [
        PathRootIr::Binding("missing".into()),
        PathRootIr::Alias("v".into()),
    ] {
        let mut ir = fixture_ir();
        ir.bundle.policies[0].requirements = vec![path(root, &[])];
        assert_plan_error(&ir, None, "unknown");
    }
    for name in ["latest", "joined"] {
        let mut ir = fixture_ir();
        query_mut(&mut ir, "latest").select.value = path(PathRootIr::Binding(name.into()), &[]);
        assert_plan_error(&ir, Some("latest"), "unknown or forward binding");
    }
    let mut ir = fixture_ir();
    let query = query_mut(&mut ir, "joined");
    let mut later = query.joins[0].clone();
    later.relation.alias = "later".into();
    query.joins[0].on = path(PathRootIr::Alias("later".into()), &["step"]);
    query.joins.push(later);
    // Preserve canonical ordering so this test isolates JOIN visibility.
    let mut keys = query.stable_tie_breakers[2..].to_vec();
    for key in &mut keys {
        key.alias = "later".into();
    }
    query.stable_tie_breakers.extend(keys);
    assert_plan_error(&ir, Some("joined"), "out-of-scope alias");
}

#[test]
fn aggregate_arity_nesting_and_quantifier_placement_are_validated() {
    for (function, argument, message) in [
        (
            AggregateIr::Count,
            Some(Box::new(boolean(true))),
            "COUNT takes no argument",
        ),
        (AggregateIr::Sum, None, "require an argument"),
        (AggregateIr::Min, None, "require an argument"),
        (AggregateIr::Max, None, "require an argument"),
        (
            AggregateIr::Sum,
            Some(Box::new(ExprIr::Array {
                items: vec![count()],
            })),
            "nested aggregates",
        ),
    ] {
        let mut ir = fixture_ir();
        query_mut(&mut ir, "refund_count").select.value = ExprIr::Aggregate { function, argument };
        assert_plan_error(&ir, Some("refund_count"), message);
    }
    let mut ir = fixture_ir();
    query_mut(&mut ir, "refund_count").select.value = quantifier(
        "x",
        ExprIr::Array {
            items: vec![boolean(true)],
        },
        count(),
    );
    assert_plan_error(&ir, Some("refund_count"), "aggregate used outside");

    for stage in ["trigger", "requirement", "join", "where", "group"] {
        let mut ir = fixture_ir();
        match stage {
            "trigger" => ir.bundle.policies[0].trigger.filters = vec![count()],
            "requirement" => ir.bundle.policies[0].requirements = vec![count()],
            "join" => query_mut(&mut ir, "joined").joins[0].on = count(),
            "where" => query_mut(&mut ir, "joined").filters = vec![count()],
            "group" => query_mut(&mut ir, "joined").group_by = vec![count()],
            _ => unreachable!(),
        }
        assert_plan_error(
            &ir,
            if matches!(stage, "trigger" | "requirement") {
                None
            } else {
                Some("joined")
            },
            "aggregate used outside",
        );
    }
}

#[test]
fn quantifier_variables_are_lexically_scoped() {
    let collection = ExprIr::Array {
        items: vec![boolean(true)],
    };
    let variable = path(PathRootIr::Variable("x".into()), &[]);
    let valid = quantifier("x", collection.clone(), variable.clone());
    let mut ir = fixture_ir();
    ir.bundle.policies[0].requirements = vec![valid.clone(), valid.clone()];
    build_logical_plan(&ir).unwrap();
    for expression in [
        variable.clone(),
        quantifier("x", variable.clone(), boolean(true)),
        ExprIr::Array {
            items: vec![valid, variable],
        },
    ] {
        ir.bundle.policies[0].requirements = vec![expression];
        assert_plan_error(&ir, None, "unbound quantifier variable");
    }
    for name in ["event", "env", "latest"] {
        ir.bundle.policies[0].requirements =
            vec![quantifier(name, collection.clone(), boolean(true))];
        assert_plan_error(&ir, None, "shadows an existing name");
    }
    ir.bundle.policies[0].requirements = vec![quantifier(
        "x",
        collection.clone(),
        quantifier("x", collection, boolean(true)),
    )];
    assert_plan_error(&ir, None, "shadows an existing name");
}

#[test]
fn relation_aliases_and_quantifiers_cannot_shadow_visible_names() {
    for name in ["event", "env", "latest"] {
        let mut ir = fixture_ir();
        let query = query_mut(&mut ir, "joined");
        query.from.alias = name.into();
        for key in &mut query.stable_tie_breakers[..2] {
            key.alias = name.into();
        }
        assert_plan_error(&ir, Some("joined"), "shadows an existing name");
    }
    let mut ir = fixture_ir();
    let query = query_mut(&mut ir, "joined");
    query.filters = vec![quantifier(
        "v",
        ExprIr::Array {
            items: vec![boolean(true)],
        },
        boolean(true),
    )];
    assert_plan_error(&ir, Some("joined"), "shadows an existing name");

    let query = query_mut(&mut ir, "joined");
    query.filters.clear();
    query.joins[0].relation.alias = "v".into();
    for key in &mut query.stable_tie_breakers[2..] {
        key.alias = "v".into();
    }
    assert_plan_error(&ir, Some("joined"), "duplicate relation alias");
}

#[test]
fn malformed_stable_ordering_is_rejected_for_all_row_selections() {
    for binding in ["latest", "joined", "first_total", "distinct_customers"] {
        for defect in [
            "empty",
            "missing",
            "alias",
            "kind",
            "direction",
            "duplicate",
            "reordered",
        ] {
            let mut ir = fixture_ir();
            let keys = &mut query_mut(&mut ir, binding).stable_tie_breakers;
            match defect {
                "empty" => keys.clear(),
                "missing" => {
                    keys.pop();
                }
                "alias" => keys[0].alias = "unknown".into(),
                "kind" => {
                    keys[0].key = if keys[0].key == StableKeyIr::BindingPosition {
                        StableKeyIr::Step
                    } else {
                        StableKeyIr::BindingPosition
                    }
                }
                "direction" => {
                    keys[0].direction = if keys[0].direction == OrderDirectionIr::Asc {
                        OrderDirectionIr::Desc
                    } else {
                        OrderDirectionIr::Asc
                    }
                }
                "duplicate" => keys.push(keys[0].clone()),
                "reordered" if keys.len() > 1 => keys.swap(0, 1),
                "reordered" => continue,
                _ => unreachable!(),
            }
            assert_plan_error(&ir, Some(binding), "stable ordering keys");
        }
    }
}

#[test]
fn latest_join_order_and_scan_projection_are_preserved() {
    let mut ir = fixture_ir();
    let query = query_mut(&mut ir, "joined");
    query.select.mode = SelectModeIr::Latest;
    query.order_by.clear();
    for key in &mut query.stable_tie_breakers {
        if key.key == StableKeyIr::Step {
            key.direction = OrderDirectionIr::Desc;
        }
    }
    let expected = query
        .stable_tie_breakers
        .iter()
        .map(|key| LogicalSortKey {
            key: LogicalSortKeyKind::Stable {
                alias: key.alias.clone(),
                key: key.key,
            },
            direction: key.direction,
        })
        .collect::<Vec<_>>();
    let binding = &mut ir.bundle.policies[0].bindings[1];
    if let TypeIr::Array { items } = &binding.result_type {
        binding.result_type = TypeIr::Optional {
            inner: items.clone(),
        };
    }
    ir.bundle.policies[0].bindings.truncate(2);
    ir.bundle.policies[0].requirements.clear();
    let plan = build_logical_plan(&ir).unwrap();
    let policy = &plan.bundle.policies[0];
    assert!(reachable_nodes(policy, policy.bindings[1].root).iter().any(|id| {
        matches!(&policy.nodes[id.0 as usize].operator, LogicalOperator::Sort { keys, .. } if *keys == expected)
    }));
    for node in &policy.nodes {
        if let LogicalOperator::Scan {
            required_fields, ..
        } = &node.operator
        {
            assert_eq!(*required_fields, None);
        }
    }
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
        LogicalOperator::TopK { .. } => "top_k",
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
        | LogicalOperator::TopK { input, .. }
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
            | LogicalOperator::TopK { input, .. }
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
        LogicalOperator::Sort { keys, .. } | LogicalOperator::TopK { keys, .. } => {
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
