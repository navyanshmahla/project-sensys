use super::*;
use crate::logical_plan::ir::*;
use crate::logical_plan::planner::build_logical_plan;
use crate::policy_ir::*;
use proptest::prelude::*;

fn num(n: i64) -> ExprIr {
    ExprIr::Literal {
        value: LiteralIr::Number(ExactNumberIr {
            numerator: n.to_string(),
            denominator: "1".into(),
        }),
    }
}
fn boolean(value: bool) -> ExprIr {
    ExprIr::Literal {
        value: LiteralIr::Boolean(value),
    }
}
fn path(root: PathRootIr, fields: &[&str]) -> ExprIr {
    ExprIr::Path {
        root,
        segments: fields.iter().map(|s| (*s).into()).collect(),
    }
}
fn alias(name: &str, fields: &[&str]) -> ExprIr {
    path(PathRootIr::Alias(name.into()), fields)
}
fn binding(name: &str) -> ExprIr {
    path(PathRootIr::Binding(name.into()), &[])
}
fn binary(op: BinaryOpIr, left: ExprIr, right: ExprIr) -> ExprIr {
    ExprIr::Binary {
        op,
        left: Box::new(left),
        right: Box::new(right),
    }
}
fn unary(op: UnaryOpIr, expr: ExprIr) -> ExprIr {
    ExprIr::Unary {
        op,
        expr: Box::new(expr),
    }
}
fn exists(name: &str) -> ExprIr {
    unary(UnaryOpIr::Exists, binding(name))
}
/// Demands an array binding's full value (ordering and projection) and is
/// always true: `ALL(v IN name, TRUE)`.
fn demand_all(name: &str) -> ExprIr {
    ExprIr::CollectionQuantifier {
        quantifier: CollectionQuantifierIr::All,
        variable: "v".into(),
        collection: Box::new(binding(name)),
        predicate: Box::new(boolean(true)),
    }
}
/// Demands a scalar binding's value: `name == name`.
fn demand_value(name: &str) -> ExprIr {
    binary(BinaryOpIr::Eq, binding(name), binding(name))
}
fn aggregate(function: AggregateIr, argument: Option<ExprIr>) -> ExprIr {
    ExprIr::Aggregate {
        function,
        argument: argument.map(Box::new),
    }
}
fn record(fields: Vec<(&str, ExprIr)>) -> ExprIr {
    ExprIr::Record {
        fields: fields
            .into_iter()
            .map(|(name, value)| RecordFieldIr {
                name: name.into(),
                value,
            })
            .collect(),
    }
}
fn relation(tool: &str, alias: &str) -> RelationIr {
    RelationIr {
        source: RelationSourceIr::ToolStream {
            tool: tool.into(),
            status: HistoricalStatusIr::Completed,
        },
        alias: alias.into(),
        temporal: None,
    }
}
fn query(mode: SelectModeIr, value: ExprIr) -> QueryIr {
    QueryIr {
        select: SelectIr { mode, value },
        from: relation("read", "r"),
        joins: Vec::new(),
        filters: Vec::new(),
        temporal: None,
        group_by: Vec::new(),
        having: None,
        order_by: Vec::new(),
        stable_tie_breakers: vec![
            StableOrderKeyIr {
                alias: "r".into(),
                key: StableKeyIr::Step,
                direction: if mode == SelectModeIr::Latest {
                    OrderDirectionIr::Desc
                } else {
                    OrderDirectionIr::Asc
                },
            },
            StableOrderKeyIr {
                alias: "r".into(),
                key: StableKeyIr::ToolCallId,
                direction: OrderDirectionIr::Asc,
            },
        ],
    }
}
fn bound(name: &str, query: QueryIr) -> BindingIr {
    let result_type = match query.select.mode {
        SelectModeIr::All | SelectModeIr::Distinct => TypeIr::Array {
            items: Box::new(TypeIr::Any),
        },
        SelectModeIr::First | SelectModeIr::Latest => TypeIr::Optional {
            inner: Box::new(TypeIr::Any),
        },
        SelectModeIr::Scalar => TypeIr::Any,
    };
    BindingIr {
        name: name.into(),
        query,
        result_type,
    }
}
fn program(bindings: Vec<BindingIr>, requirements: Vec<ExprIr>) -> CompiledPolicyProgramIr {
    CompiledPolicyProgramIr {
        ir_version: POLICY_IR_VERSION,
        tool_registry: ["read", "other", "act"]
            .into_iter()
            .map(|name| ToolSchemaIr {
                name: name.into(),
                args: vec![],
                result: vec![],
            })
            .collect(),
        environment: None,
        agents: Vec::new(),
        runtime: RuntimeDefaultsIr {
            unmatched_tool: DecisionIr::Warn,
            malformed_event: DecisionIr::Block,
            missing_value: DecisionIr::Block,
            evaluation_error: DecisionIr::Block,
            max_lateness: None,
        },
        bundle: PolicyBundleIr {
            policy_bundle_id: "test".into(),
            version: "2".into(),
            environment_id: "test".into(),
            policies: vec![PolicyRuleIr {
                policy_id: "p".into(),
                description: String::new(),
                trigger: TriggerIr {
                    tool: "act".into(),
                    filters: Vec::new(),
                },
                bindings,
                requirements,
                effects: EffectsIr {
                    on_pass: DecisionIr::Allow,
                    on_fail: DecisionIr::Warn,
                    on_missing: DecisionIr::RequireHumanApproval,
                    on_error: DecisionIr::Block,
                },
            }],
        },
    }
}
fn event(step: u64, n: i64) -> Event {
    Event {
        tool: "read".into(),
        status: EventStatus::Completed,
        step,
        timestamp: BigInt::from(step * 10),
        tool_call_id: format!("call-{step}"),
        payload: BTreeMap::from([(
            "args".into(),
            Value::record([
                ("n", Value::number(n)),
                (
                    "group",
                    Value::String(if n % 2 == 0 { "b" } else { "a" }.into()),
                ),
            ]),
        )]),
    }
}
fn input(history: Vec<Event>) -> Input {
    let mut current = event(10, 10);
    current.tool = "act".into();
    current.status = EventStatus::Proposed;
    Input {
        event: current,
        history,
        environment: Value::Record(BTreeMap::new()),
    }
}
fn equivalent(program: &CompiledPolicyProgramIr, input: &Input) -> Evaluation {
    let ir = evaluate_ir(program, input);
    let plan = build_logical_plan(program).unwrap();
    assert_eq!(ir, evaluate_plan(&plan, input));
    crate::core_ir::tests::parity::assert_parity(program, input);
    ir
}
fn selected(query: QueryIr, input: &Input) -> EvalResult<Value> {
    let p = program(vec![bound("x", query)], vec![exists("x")]);
    let plan = build_logical_plan(&p).unwrap();
    let ir = evaluate_ir_binding(&p.bundle.policies[0], input, "x");
    assert_eq!(
        ir,
        evaluate_plan_binding(&plan.bundle.policies[0], input, "x")
    );
    equivalent(&p, input);
    crate::core_ir::tests::parity::assert_let_parity(&p, 0, input, "x");
    ir.value
}
fn division_by_zero() -> ExprIr {
    binary(BinaryOpIr::Divide, num(1), num(0))
}

#[test]
fn exact_numbers_are_canonical_and_unbounded() {
    let huge = "100000000000000000000000000000000000000000000000000000000000000000000000000000000000000001";
    let n = Exact::parse(huge, "3").unwrap();
    assert_eq!(n.numerator().to_string(), huge);
    assert_eq!(n.denominator().to_string(), "3");
    assert_eq!(Exact::new(2, -4).unwrap(), Exact::new(-1, 2).unwrap());
    assert_eq!(Exact::new(0, 987).unwrap(), Exact::integer(0));
    assert!(
        Exact::parse("9007199254740993", "1").unwrap()
            > Exact::parse("9007199254740992", "1").unwrap()
    );
    let third = Value::rational("1", "3").unwrap();
    let two_thirds = Value::rational("2", "3").unwrap();
    assert_eq!(
        value::binary(BinaryOpIr::Add, third.clone(), two_thirds).unwrap(),
        Value::number(1)
    );
    assert_eq!(
        value::binary(
            BinaryOpIr::Multiply,
            Value::Number(n.clone()),
            Value::number(3)
        )
        .unwrap(),
        Value::Number(Exact::parse(huge, "1").unwrap())
    );
    assert_eq!(
        value::binary(BinaryOpIr::Divide, Value::number(1), Value::number(3)).unwrap(),
        third
    );
    assert!(Exact::new(1, 0).is_err());
    assert!(Exact::parse("1.5", "1").is_err());
    assert!(value::binary(BinaryOpIr::Divide, Value::number(1), Value::number(0)).is_err());
}

#[test]
fn expressions_cover_exact_arithmetic_comparisons_membership_and_temporal_algebra() {
    let mut requirements = Vec::new();
    for (op, a, b, expected) in [
        (BinaryOpIr::Add, 2, 3, 5),
        (BinaryOpIr::Subtract, 2, 3, -1),
        (BinaryOpIr::Multiply, 2, 3, 6),
        (BinaryOpIr::Divide, 6, 3, 2),
    ] {
        requirements.push(binary(
            BinaryOpIr::Eq,
            binary(op, num(a), num(b)),
            num(expected),
        ));
    }
    for op in [BinaryOpIr::Lt, BinaryOpIr::Lte, BinaryOpIr::Neq] {
        requirements.push(binary(op, num(2), num(3)));
    }
    for op in [BinaryOpIr::Gt, BinaryOpIr::Gte] {
        requirements.push(binary(op, num(3), num(2)));
    }
    requirements.push(binary(
        BinaryOpIr::Eq,
        unary(UnaryOpIr::Negate, num(3)),
        num(-3),
    ));
    requirements.push(binary(
        BinaryOpIr::Eq,
        unary(UnaryOpIr::Positive, num(3)),
        num(3),
    ));
    requirements.push(unary(UnaryOpIr::Not, boolean(false)));
    let array = ExprIr::Array {
        items: vec![num(2), num(3)],
    };
    requirements.push(binary(BinaryOpIr::In, num(2), array.clone()));
    requirements.push(binary(BinaryOpIr::NotIn, num(4), array));
    requirements.push(binary(
        BinaryOpIr::Eq,
        ExprIr::Literal {
            value: LiteralIr::Null,
        },
        ExprIr::Literal {
            value: LiteralIr::Null,
        },
    ));
    let timestamp = path(PathRootIr::Event, &["metadata", "timestamp"]);
    let duration = ExprIr::Literal {
        value: LiteralIr::Duration {
            nanoseconds: "1000000000000000000000000000000".into(),
        },
    };
    requirements.push(binary(
        BinaryOpIr::Eq,
        binary(
            BinaryOpIr::Subtract,
            binary(BinaryOpIr::Add, timestamp.clone(), duration.clone()),
            timestamp,
        ),
        duration,
    ));
    assert_eq!(
        equivalent(&program(vec![], requirements), &input(vec![])).policies[0].outcome,
        Outcome::Pass
    );
}

#[test]
fn exists_means_nonempty_collection_but_any_present_scalar_including_null() {
    for (value, present) in [
        (Value::Missing, false),
        (Value::Null, true),
        (Value::Boolean(false), true),
        (Value::number(0), true),
        (Value::String(String::new()), true),
        (Value::Array(vec![]), false),
        (Value::Array(vec![Value::Null]), true),
        (Value::Record(BTreeMap::new()), true),
    ] {
        let mut data = input(vec![]);
        data.environment = Value::record([("x", value)]);
        let expression = path(PathRootIr::Environment, &["x"]);
        let p = program(
            vec![],
            vec![
                binary(
                    BinaryOpIr::Eq,
                    unary(UnaryOpIr::Exists, expression.clone()),
                    boolean(present),
                ),
                binary(
                    BinaryOpIr::Eq,
                    unary(UnaryOpIr::NotExists, expression),
                    boolean(!present),
                ),
            ],
        );
        assert_eq!(equivalent(&p, &data).policies[0].outcome, Outcome::Pass);
    }
    let data = input(vec![event(1, 1)]);
    assert_eq!(
        selected(
            query(
                SelectModeIr::First,
                ExprIr::Literal {
                    value: LiteralIr::Null
                }
            ),
            &data
        ),
        Ok(Value::Null)
    );
    let p = program(
        vec![bound("x", query(SelectModeIr::All, num(1)))],
        vec![exists("x")],
    );
    assert_eq!(
        equivalent(&p, &input(vec![])).policies[0].outcome,
        Outcome::Fail
    );
    assert_eq!(equivalent(&p, &data).policies[0].outcome, Outcome::Pass);
}

#[test]
fn bindings_are_lazy_cached_and_reset_for_each_decision() {
    let bindings = vec![
        bound("unused", query(SelectModeIr::All, division_by_zero())),
        bound("used", query(SelectModeIr::All, alias("r", &["args", "n"]))),
    ];
    // Two value demands share a cache; the row-presence demand has its own cache.
    let p = program(
        bindings.clone(),
        vec![demand_all("used"), demand_all("used"), exists("used")],
    );
    let data = input(vec![event(1, 7)]);
    let result = equivalent(&p, &data);
    assert_eq!(result.policies[0].outcome, Outcome::Pass);
    assert_eq!(
        result.policies[0].binding_evaluations,
        BTreeMap::from([("used".into(), 2)])
    );
    assert_eq!(
        result.policies[0].binding_values["used"],
        Ok(Value::Array(vec![Value::number(7)]))
    );
    assert_eq!(result.policies[0].binding_presence["used"], Ok(true));
    let second = equivalent(&p, &input(vec![event(1, 99)]));
    assert_eq!(
        second.policies[0].binding_values["used"],
        Ok(Value::Array(vec![Value::number(99)]))
    );

    // Existence-only demands never compute the value.
    let p = program(bindings, vec![exists("used"), exists("used")]);
    let result = equivalent(&p, &data);
    assert_eq!(result.policies[0].outcome, Outcome::Pass);
    assert_eq!(
        result.policies[0].binding_evaluations,
        BTreeMap::from([("used".into(), 1)])
    );
    assert!(result.policies[0].binding_values.is_empty());
    assert_eq!(result.policies[0].binding_presence["used"], Ok(true));
}

#[test]
fn requirements_and_booleans_short_circuit_before_unused_binding_errors() {
    for requirements in [
        vec![boolean(false), exists("bad")],
        vec![binary(BinaryOpIr::And, boolean(false), exists("bad"))],
        vec![binary(BinaryOpIr::Or, boolean(true), exists("bad"))],
    ] {
        let p = program(
            vec![bound("bad", query(SelectModeIr::All, division_by_zero()))],
            requirements,
        );
        let result = equivalent(&p, &input(vec![event(1, 1)]));
        assert!(result.policies[0].binding_evaluations.is_empty());
        assert!(matches!(
            result.policies[0].outcome,
            Outcome::Pass | Outcome::Fail
        ));
    }
    let absent = path(PathRootIr::Environment, &["absent"]);
    let guarded = program(
        vec![],
        vec![
            unary(UnaryOpIr::Exists, absent.clone()),
            binary(BinaryOpIr::Eq, absent.clone(), num(0)),
        ],
    );
    assert_eq!(
        equivalent(&guarded, &input(vec![])).policies[0].outcome,
        Outcome::Fail
    );
    assert_eq!(
        equivalent(
            &program(vec![], vec![binary(BinaryOpIr::Eq, absent, num(0))]),
            &input(vec![])
        )
        .policies[0]
            .outcome,
        Outcome::Missing
    );
}

#[test]
fn referenced_queries_preserve_late_filter_projection_sort_and_join_errors() {
    let data = input(vec![event(1, 1), event(2, 0)]);
    let inverse = binary(BinaryOpIr::Divide, num(1), alias("r", &["args", "n"]));
    for mode in [SelectModeIr::All, SelectModeIr::First, SelectModeIr::Latest] {
        let mut q = query(mode, num(1));
        q.filters
            .push(binary(BinaryOpIr::Gt, inverse.clone(), num(0)));
        assert_eq!(selected(q, &data), Err(error("division by zero")));
    }
    assert_eq!(
        selected(query(SelectModeIr::All, inverse.clone()), &data),
        Err(error("division by zero"))
    );
    let mut q = query(SelectModeIr::First, num(1));
    q.order_by.push(OrderKeyIr {
        expr: inverse.clone(),
        direction: OrderDirectionIr::Asc,
    });
    assert_eq!(selected(q, &data), Err(error("division by zero")));
    let mut q = query(SelectModeIr::First, num(1));
    q.joins.push(JoinIr {
        relation: relation("read", "s"),
        on: binary(
            BinaryOpIr::Gt,
            binary(BinaryOpIr::Divide, num(1), alias("s", &["args", "n"])),
            num(0),
        ),
    });
    q.stable_tie_breakers
        .extend(
            [StableKeyIr::Step, StableKeyIr::ToolCallId].map(|key| StableOrderKeyIr {
                alias: "s".into(),
                key,
                direction: OrderDirectionIr::Asc,
            }),
        );
    assert_eq!(selected(q, &data), Err(error("division by zero")));
    // FIRST projects only the selected row, but all preceding stages are eager.
    assert_eq!(
        selected(query(SelectModeIr::First, inverse), &data),
        Ok(Value::number(1))
    );
}

#[test]
fn exists_does_not_swallow_query_missing_or_error_and_failures_are_observable() {
    let q = query(
        SelectModeIr::Scalar,
        aggregate(AggregateIr::Sum, Some(alias("r", &["args", "absent"]))),
    );
    let p = program(vec![bound("x", q)], vec![exists("x")]);
    let result = equivalent(&p, &input(vec![event(1, 0)]));
    assert_eq!(result.policies[0].outcome, Outcome::Missing);
    assert_eq!(result.policies[0].binding_values["x"], Err(Fault::Missing));
    assert_eq!(result.policies[0].binding_evaluations["x"], 1);
}

#[test]
fn temporal_windows_have_exact_boundaries_and_source_overrides() {
    let data = input(vec![
        event(4, 4),
        event(5, 5),
        event(9, 9),
        event(10, 10),
        event(11, 11),
    ]);
    let mut q = query(SelectModeIr::All, alias("r", &["step"]));
    q.temporal = Some(TemporalScopeIr::WithinSteps { steps: 5 });
    assert_eq!(
        selected(q.clone(), &data),
        Ok(Value::Array(vec![Value::number(5), Value::number(9)]))
    );
    q.from.temporal = Some(TemporalScopeIr::WithinSteps { steps: 1 });
    assert_eq!(
        selected(q.clone(), &data),
        Ok(Value::Array(vec![Value::number(9)]))
    );
    q.from.temporal = None;
    q.temporal = Some(TemporalScopeIr::Before {
        anchor: path(PathRootIr::Event, &["step"]),
    });
    assert_eq!(
        selected(q.clone(), &data),
        Ok(Value::Array(vec![
            Value::number(4),
            Value::number(5),
            Value::number(9)
        ]))
    );
    q.temporal = Some(TemporalScopeIr::WithinSteps { steps: u64::MAX });
    let mut early = input(vec![event(0, 1), event(1, 1)]);
    early.event.step = 1;
    assert_eq!(
        selected(q, &early),
        Ok(Value::Array(vec![Value::number(0)]))
    );
}

#[test]
fn duration_window_includes_lower_and_current_time_but_not_current_step_or_future_time() {
    let mut data = input((1..=6).map(|step| event(step, 1)).collect());
    let base: BigInt = "100000000000000000000000000000000000000000000000000"
        .parse()
        .unwrap();
    data.event.timestamp = base.clone();
    data.event.step = 6;
    for (event, offset) in data.history.iter_mut().zip([-11, -10, -1, 0, 1, 0]) {
        event.timestamp = &base + offset;
    }
    let mut q = query(SelectModeIr::All, alias("r", &["step"]));
    q.temporal = Some(TemporalScopeIr::WithinDuration {
        nanoseconds: "10".into(),
    });
    assert_eq!(
        selected(q, &data),
        Ok(Value::Array(vec![
            Value::number(2),
            Value::number(3),
            Value::number(4)
        ]))
    );
}

#[test]
fn scans_match_both_tool_and_status_and_latest_uses_declared_stable_keys() {
    let mut failed = event(3, 30);
    failed.status = EventStatus::Failed;
    let mut other = event(4, 40);
    other.tool = "other".into();
    let mut proposed = event(5, 50);
    proposed.status = EventStatus::Proposed;
    let data = input(vec![event(2, 20), failed, other, proposed, event(1, 10)]);
    let mut q = query(SelectModeIr::Latest, alias("r", &["args", "n"]));
    assert_eq!(selected(q.clone(), &data), Ok(Value::number(20)));
    q.from.source = RelationSourceIr::ToolStream {
        tool: "read".into(),
        status: HistoricalStatusIr::Failed,
    };
    assert_eq!(selected(q, &data), Ok(Value::number(30)));
}

#[test]
fn aggregate_empty_identities_and_nonempty_values() {
    for (function, expected) in [
        (AggregateIr::Count, Value::number(0)),
        (AggregateIr::Sum, Value::number(0)),
        (AggregateIr::Min, Value::Missing),
        (AggregateIr::Max, Value::Missing),
    ] {
        let argument = (function != AggregateIr::Count).then(|| alias("r", &["args", "n"]));
        let q = query(SelectModeIr::Scalar, aggregate(function, argument));
        assert_eq!(selected(q, &input(vec![])), Ok(expected));
    }
    let q = query(
        SelectModeIr::Scalar,
        record(vec![
            ("count", aggregate(AggregateIr::Count, None)),
            (
                "sum",
                aggregate(AggregateIr::Sum, Some(alias("r", &["args", "n"]))),
            ),
            (
                "min",
                aggregate(AggregateIr::Min, Some(alias("r", &["args", "n"]))),
            ),
            (
                "max",
                aggregate(AggregateIr::Max, Some(alias("r", &["args", "n"]))),
            ),
        ]),
    );
    assert_eq!(
        selected(q, &input(vec![event(1, 2), event(2, -1), event(3, 5)])),
        Ok(Value::record([
            ("count", Value::number(3)),
            ("sum", Value::number(6)),
            ("min", Value::number(-1)),
            ("max", Value::number(5))
        ]))
    );
}

#[test]
fn grouped_results_sort_by_group_values_not_encounter_order_and_having_is_post_aggregate() {
    let key = alias("r", &["args", "group"]);
    let sum = aggregate(AggregateIr::Sum, Some(alias("r", &["args", "n"])));
    let mut q = query(
        SelectModeIr::All,
        record(vec![("key", key.clone()), ("sum", sum.clone())]),
    );
    q.group_by.push(key);
    q.having = Some(binary(BinaryOpIr::Gt, sum, num(0)));
    q.order_by.push(OrderKeyIr {
        expr: num(0),
        direction: OrderDirectionIr::Desc,
    });
    assert_eq!(
        selected(
            q.clone(),
            &input(vec![event(1, 2), event(2, 3), event(3, 4)])
        ),
        Ok(Value::Array(vec![
            Value::record([
                ("key", Value::String("a".into())),
                ("sum", Value::number(3))
            ]),
            Value::record([
                ("key", Value::String("b".into())),
                ("sum", Value::number(6))
            ]),
        ]))
    );
    assert_eq!(selected(q, &input(vec![])), Ok(Value::Array(vec![])));
}

#[test]
fn aggregate_stage_preserves_errors_even_when_having_is_false() {
    let mut q = query(
        SelectModeIr::Scalar,
        aggregate(AggregateIr::Sum, Some(division_by_zero())),
    );
    q.having = Some(boolean(false));
    assert_eq!(
        selected(q, &input(vec![event(1, 1)])),
        Err(error("division by zero"))
    );
}

#[test]
fn distinct_preserves_first_in_sorted_order_with_exact_structural_equality() {
    let mut q = query(
        SelectModeIr::Distinct,
        record(vec![("n", alias("r", &["args", "n"]))]),
    );
    q.order_by.push(OrderKeyIr {
        expr: alias("r", &["step"]),
        direction: OrderDirectionIr::Desc,
    });
    assert_eq!(
        selected(q, &input(vec![event(1, 1), event(2, 2), event(3, 1)])),
        Ok(Value::Array(vec![
            Value::record([("n", Value::number(1))]),
            Value::record([("n", Value::number(2))]),
        ]))
    );
    let mut a = event(1, 0);
    let mut b = event(2, 0);
    a.payload.insert(
        "args".into(),
        Value::record([("n", Value::rational("1", "2").unwrap())]),
    );
    b.payload.insert(
        "args".into(),
        Value::record([("n", Value::rational("2", "4").unwrap())]),
    );
    assert_eq!(
        selected(
            query(SelectModeIr::Distinct, alias("r", &["args", "n"])),
            &input(vec![a, b])
        ),
        Ok(Value::Array(vec![Value::rational("1", "2").unwrap()]))
    );
}

#[test]
fn relation_binding_positions_are_stable_dependencies_are_cached_and_not_rescoped() {
    let mut original = query(SelectModeIr::All, alias("r", &[]));
    original.temporal = Some(TemporalScopeIr::WithinSteps { steps: 10 });
    original.order_by.push(OrderKeyIr {
        expr: alias("r", &["step"]),
        direction: OrderDirectionIr::Desc,
    });
    let mut q = query(SelectModeIr::All, alias("b", &["step"]));
    q.from = RelationIr {
        source: RelationSourceIr::Binding {
            name: "original".into(),
        },
        alias: "b".into(),
        temporal: None,
    };
    q.joins.push(JoinIr {
        relation: relation("other", "s"),
        on: boolean(true),
    });
    q.temporal = Some(TemporalScopeIr::WithinSteps { steps: 1 });
    q.stable_tie_breakers = vec![StableOrderKeyIr {
        alias: "b".into(),
        key: StableKeyIr::BindingPosition,
        direction: OrderDirectionIr::Asc,
    }];
    q.stable_tie_breakers
        .extend(
            [StableKeyIr::Step, StableKeyIr::ToolCallId].map(|key| StableOrderKeyIr {
                alias: "s".into(),
                key,
                direction: OrderDirectionIr::Asc,
            }),
        );
    let p = program(
        vec![bound("original", original), bound("derived", q)],
        vec![demand_all("derived"), exists("original"), exists("derived")],
    );
    let mut other = event(9, 0);
    other.tool = "other".into();
    let result = equivalent(&p, &input(vec![event(1, 1), event(5, 5), other]));
    assert_eq!(
        result.policies[0].binding_values["derived"],
        Ok(Value::Array(vec![Value::number(5), Value::number(1)]))
    );
    assert_eq!(
        result.policies[0].binding_evaluations,
        BTreeMap::from([("original".into(), 2), ("derived".into(), 2)])
    );
}

#[test]
fn collection_quantifiers_are_vacuous_and_short_circuit_with_lexical_variables() {
    for (quantifier, expected) in [
        (CollectionQuantifierIr::All, true),
        (CollectionQuantifierIr::Any, false),
        (CollectionQuantifierIr::None, true),
    ] {
        let expr = ExprIr::CollectionQuantifier {
            quantifier,
            variable: "x".into(),
            collection: Box::new(ExprIr::Array { items: vec![] }),
            predicate: Box::new(division_by_zero()),
        };
        let p = program(
            vec![],
            vec![binary(BinaryOpIr::Eq, expr, boolean(expected))],
        );
        assert_eq!(
            equivalent(&p, &input(vec![])).policies[0].outcome,
            Outcome::Pass
        );
    }
    for (quantifier, expected) in [
        (CollectionQuantifierIr::All, false),
        (CollectionQuantifierIr::Any, true),
        (CollectionQuantifierIr::None, false),
    ] {
        let test = binary(
            BinaryOpIr::Eq,
            path(PathRootIr::Variable("x".into()), &[]),
            num(1),
        );
        let predicate = if quantifier == CollectionQuantifierIr::All {
            binary(
                BinaryOpIr::And,
                unary(UnaryOpIr::Not, test),
                division_by_zero(),
            )
        } else {
            binary(BinaryOpIr::Or, test, division_by_zero())
        };
        let expr = ExprIr::CollectionQuantifier {
            quantifier,
            variable: "x".into(),
            collection: Box::new(ExprIr::Array {
                items: vec![num(1), num(0)],
            }),
            predicate: Box::new(predicate),
        };
        assert_eq!(
            equivalent(
                &program(
                    vec![],
                    vec![binary(BinaryOpIr::Eq, expr, boolean(expected))]
                ),
                &input(vec![])
            )
            .policies[0]
                .outcome,
            Outcome::Pass
        );
    }
}

#[test]
fn applicability_errors_and_all_policy_decisions_are_preserved() {
    let mut p = program(vec![], vec![boolean(true)]);
    let pass = p.bundle.policies[0].clone();
    for (name, filters, requirements) in [
        ("skip", vec![boolean(false), division_by_zero()], vec![]),
        (
            "missing",
            vec![path(PathRootIr::Environment, &["missing"])],
            vec![],
        ),
        ("error", vec![], vec![division_by_zero()]),
        ("fail", vec![], vec![boolean(false)]),
    ] {
        let mut policy = pass.clone();
        policy.policy_id = name.into();
        policy.trigger.filters = filters;
        policy.requirements = requirements;
        p.bundle.policies.push(policy);
    }
    let result = equivalent(&p, &input(vec![]));
    assert_eq!(result.decision, DecisionIr::Block);
    assert_eq!(
        result
            .policies
            .iter()
            .map(|p| p.outcome)
            .collect::<Vec<_>>(),
        vec![
            Outcome::Pass,
            Outcome::NotApplicable,
            Outcome::Missing,
            Outcome::Error,
            Outcome::Fail
        ]
    );
    let mut data = input(vec![]);
    data.event.tool = "unmatched".into();
    let result = equivalent(&p, &data);
    assert_eq!(result.decision, DecisionIr::Warn);
    assert!(result
        .policies
        .iter()
        .all(|p| p.outcome == Outcome::NotApplicable));
}

fn fuse_top_k(plan: &mut LogicalProgramPlan, count: u64) -> PlanNodeId {
    let policy = &mut plan.bundle.policies[0];
    let (index, sort_id) = policy
        .nodes
        .iter()
        .enumerate()
        .find_map(|(index, node)| match node.operator {
            LogicalOperator::Limit { input, .. } => Some((index, input)),
            _ => None,
        })
        .unwrap();
    let (input, keys) = match policy
        .nodes
        .iter()
        .find(|node| node.id == sort_id)
        .unwrap()
        .operator
        .clone()
    {
        LogicalOperator::Sort { input, keys } => (input, keys),
        _ => panic!("expected sort"),
    };
    policy.nodes[index].operator = LogicalOperator::TopK { input, keys, count };
    policy.nodes[index].id
}

#[test]
fn top_k_is_bounded_stable_and_evaluates_every_row_and_key() {
    let mut q = query(SelectModeIr::First, alias("r", &["args", "n"]));
    q.order_by.push(OrderKeyIr {
        expr: alias("r", &["args", "n"]),
        direction: OrderDirectionIr::Desc,
    });
    let p = program(vec![bound("x", q)], vec![demand_value("x")]);
    let data = input(
        (0..100)
            .map(|step| event(step, (step % 7) as i64))
            .collect(),
    );
    let mut plan = build_logical_plan(&p).unwrap();
    let id = fuse_top_k(&mut plan, 1);
    let (actual, metrics) = evaluate_plan_with_metrics(&plan, &data);
    assert_eq!(actual, evaluate_ir(&p, &data));
    assert_eq!(actual.policies[0].binding_values["x"], Ok(Value::number(6)));
    let stats = &metrics[&("p".into(), id.0)];
    assert_eq!(
        *stats,
        TopKMetrics {
            rows_examined: 100,
            key_evaluations: 300,
            peak_retained_rows: 1
        }
    );
}

#[test]
fn top_k_evaluates_every_key_only_when_the_value_is_demanded() {
    let mut q = query(SelectModeIr::First, num(1));
    q.order_by.push(OrderKeyIr {
        expr: binary(BinaryOpIr::Divide, num(1), alias("r", &["args", "n"])),
        direction: OrderDirectionIr::Asc,
    });
    let data = input(vec![event(1, 1), event(2, 0)]);
    for count in [0, 1, 5] {
        // Existence never touches ordering keys, so the bad key is never evaluated.
        let p = program(vec![bound("x", q.clone())], vec![exists("x")]);
        let mut plan = build_logical_plan(&p).unwrap();
        let id = fuse_top_k(&mut plan, count);
        let (actual, metrics) = evaluate_plan_with_metrics(&plan, &data);
        // The IR keeps FIRST (one row); only counts >= 1 are comparable.
        if count > 0 {
            assert_eq!(actual, evaluate_ir(&p, &data));
        }
        let expected = if count == 0 {
            Outcome::Fail
        } else {
            Outcome::Pass
        };
        assert_eq!(actual.policies[0].outcome, expected);
        assert!(!metrics.contains_key(&("p".into(), id.0)));

        // A value demand orders every row, so discarded rows still surface errors.
        let p = program(vec![bound("x", q.clone())], vec![demand_value("x")]);
        let mut plan = build_logical_plan(&p).unwrap();
        let id = fuse_top_k(&mut plan, count);
        let (actual, metrics) = evaluate_plan_with_metrics(&plan, &data);
        if count > 0 {
            assert_eq!(actual, evaluate_ir(&p, &data));
        }
        assert_eq!(actual.policies[0].outcome, Outcome::Error);
        assert_eq!(actual.policies[0].fault, Some(error("division by zero")));
        assert_eq!(metrics[&("p".into(), id.0)].rows_examined, 2);
        assert!(metrics[&("p".into(), id.0)].peak_retained_rows <= count as usize);
    }
}

#[test]
fn scan_projection_is_observable_and_keeps_requested_nested_shapes() {
    let p = program(
        vec![bound(
            "x",
            query(
                SelectModeIr::All,
                binary(BinaryOpIr::Add, alias("r", &["args", "n"]), num(0)),
            ),
        )],
        vec![demand_all("x")],
    );
    let data = input(vec![event(1, 3)]);
    let mut plan = build_logical_plan(&p).unwrap();
    let scan = plan.bundle.policies[0]
        .nodes
        .iter_mut()
        .find(|node| matches!(node.operator, LogicalOperator::Scan { .. }))
        .unwrap();
    if let LogicalOperator::Scan {
        required_fields, ..
    } = &mut scan.operator
    {
        *required_fields = Some(vec![
            vec!["args".into(), "n".into()],
            vec!["step".into()],
            vec!["tool_call_id".into()],
        ]);
    }
    assert_eq!(evaluate_plan(&plan, &data), evaluate_ir(&p, &data));
    if let LogicalOperator::Scan {
        required_fields, ..
    } = &mut plan.bundle.policies[0].nodes[0].operator
    {
        *required_fields = Some(vec![]);
    }
    assert_eq!(
        evaluate_plan(&plan, &data).policies[0].outcome,
        Outcome::Missing
    );
    if let LogicalOperator::Scan {
        required_fields, ..
    } = &mut plan.bundle.policies[0].nodes[0].operator
    {
        *required_fields = Some(vec![vec![]]);
    }
    assert_eq!(evaluate_plan(&plan, &data), evaluate_ir(&p, &data));
}

#[test]
fn plan_execution_uses_node_ids_not_arena_positions_and_rejects_cycles() {
    let p = program(
        vec![bound("x", query(SelectModeIr::All, num(1)))],
        vec![exists("x")],
    );
    let mut plan = build_logical_plan(&p).unwrap();
    plan.bundle.policies[0].nodes.reverse();
    assert_eq!(
        evaluate_plan(&plan, &input(vec![event(1, 0)])),
        evaluate_ir(&p, &input(vec![event(1, 0)]))
    );
    let root = plan.bundle.policies[0].bindings[0].root;
    plan.bundle.policies[0]
        .nodes
        .iter_mut()
        .find(|node| node.id == root)
        .unwrap()
        .operator = LogicalOperator::Limit {
        input: root,
        count: 1,
    };
    assert_eq!(
        evaluate_plan(&plan, &input(vec![])).policies[0].outcome,
        Outcome::Error
    );
}

#[test]
fn query_temporal_defaults_apply_to_every_raw_join_but_source_scopes_override() {
    let mut q = query(
        SelectModeIr::All,
        record(vec![
            ("left", alias("r", &["step"])),
            ("right", alias("s", &["step"])),
        ]),
    );
    q.temporal = Some(TemporalScopeIr::WithinSteps { steps: 1 });
    q.joins.push(JoinIr {
        relation: relation("other", "s"),
        on: boolean(true),
    });
    q.stable_tie_breakers
        .extend(
            [StableKeyIr::Step, StableKeyIr::ToolCallId].map(|key| StableOrderKeyIr {
                alias: "s".into(),
                key,
                direction: OrderDirectionIr::Asc,
            }),
        );
    let mut old = event(2, 0);
    old.tool = "other".into();
    let mut recent = event(9, 0);
    recent.tool = "other".into();
    let data = input(vec![event(1, 0), old, event(9, 0), recent]);
    assert_eq!(
        selected(q.clone(), &data),
        Ok(Value::Array(vec![Value::record([
            ("left", Value::number(9)),
            ("right", Value::number(9))
        ])]))
    );
    q.joins[0].relation.temporal = Some(TemporalScopeIr::WithinSteps { steps: 8 });
    assert_eq!(
        selected(q, &data),
        Ok(Value::Array(vec![
            Value::record([("left", Value::number(9)), ("right", Value::number(2))]),
            Value::record([("left", Value::number(9)), ("right", Value::number(9))]),
        ]))
    );
}

#[test]
fn an_empty_join_left_does_not_hide_errors_in_demanded_right_binding() {
    let bad = query(SelectModeIr::All, division_by_zero());
    let mut joined = query(SelectModeIr::All, num(1));
    joined.from = relation("other", "r");
    joined.joins.push(JoinIr {
        relation: RelationIr {
            source: RelationSourceIr::Binding { name: "bad".into() },
            alias: "b".into(),
            temporal: None,
        },
        on: boolean(true),
    });
    joined.stable_tie_breakers.push(StableOrderKeyIr {
        alias: "b".into(),
        key: StableKeyIr::BindingPosition,
        direction: OrderDirectionIr::Asc,
    });
    let p = program(
        vec![bound("bad", bad), bound("joined", joined)],
        vec![exists("joined")],
    );
    let result = equivalent(&p, &input(vec![event(1, 1)]));
    assert_eq!(result.policies[0].outcome, Outcome::Error);
    assert_eq!(
        result.policies[0].binding_evaluations,
        BTreeMap::from([("bad".into(), 1), ("joined".into(), 1)])
    );
}

#[test]
fn grouped_composite_keys_are_reused_in_nested_selection_and_order_by() {
    let group = binary(BinaryOpIr::Divide, alias("r", &["args", "n"]), num(3));
    let count = aggregate(AggregateIr::Count, None);
    let mut q = query(
        SelectModeIr::All,
        ExprIr::Array {
            items: vec![group.clone(), count.clone()],
        },
    );
    q.group_by = vec![group.clone()];
    q.order_by.push(OrderKeyIr {
        expr: count,
        direction: OrderDirectionIr::Desc,
    });
    q.having = Some(binary(BinaryOpIr::Gt, group, num(0)));
    assert_eq!(
        selected(
            q,
            &input(vec![event(1, 2), event(2, 1), event(3, 2), event(4, 0)])
        ),
        Ok(Value::Array(vec![
            Value::Array(vec![Value::rational("2", "3").unwrap(), Value::number(2)]),
            Value::Array(vec![Value::rational("1", "3").unwrap(), Value::number(1)]),
        ]))
    );
}

#[test]
fn nested_quantifiers_keep_outer_variables_and_restore_each_iteration() {
    let inner = ExprIr::CollectionQuantifier {
        quantifier: CollectionQuantifierIr::Any,
        variable: "y".into(),
        collection: Box::new(ExprIr::Array {
            items: vec![num(1), num(2)],
        }),
        predicate: Box::new(binary(
            BinaryOpIr::Eq,
            path(PathRootIr::Variable("x".into()), &[]),
            path(PathRootIr::Variable("y".into()), &[]),
        )),
    };
    let outer = ExprIr::CollectionQuantifier {
        quantifier: CollectionQuantifierIr::All,
        variable: "x".into(),
        collection: Box::new(ExprIr::Array {
            items: vec![num(1), num(2)],
        }),
        predicate: Box::new(inner),
    };
    assert_eq!(
        equivalent(&program(vec![], vec![outer]), &input(vec![])).policies[0].outcome,
        Outcome::Pass
    );
}

#[test]
fn scan_projection_keeps_core_values_for_temporal_and_stable_ordering() {
    let mut q = query(SelectModeIr::All, alias("r", &["args", "n"]));
    q.temporal = Some(TemporalScopeIr::WithinDuration {
        nanoseconds: "100".into(),
    });
    let p = program(vec![bound("x", q)], vec![exists("x")]);
    let data = input(vec![event(1, 1), event(2, 2)]);
    let mut plan = build_logical_plan(&p).unwrap();
    for node in &mut plan.bundle.policies[0].nodes {
        if let LogicalOperator::Scan {
            required_fields, ..
        } = &mut node.operator
        {
            *required_fields = Some(vec![vec!["args".into(), "n".into()]]);
        }
    }
    assert_eq!(evaluate_plan(&plan, &data), evaluate_ir(&p, &data));
}

#[test]
fn top_k_preserves_ties_and_evaluates_later_keys_even_when_earlier_keys_decide() {
    let q = query(SelectModeIr::All, alias("r", &["args", "n"]));
    let p = program(vec![bound("x", q)], vec![demand_all("x")]);
    let mut plan = build_logical_plan(&p).unwrap();
    let sort = plan.bundle.policies[0]
        .nodes
        .iter_mut()
        .find(|node| matches!(node.operator, LogicalOperator::Sort { .. }))
        .unwrap();
    let input_node = match sort.operator {
        LogicalOperator::Sort { input, .. } => input,
        _ => unreachable!(),
    };
    let id = sort.id;
    sort.operator = LogicalOperator::TopK {
        input: input_node,
        keys: vec![],
        count: 2,
    };
    let data = input(vec![event(3, 3), event(1, 1), event(2, 2)]);
    let (result, metrics) = evaluate_plan_with_metrics(&plan, &data);
    assert_eq!(
        result.policies[0].binding_values["x"],
        Ok(Value::Array(vec![Value::number(3), Value::number(1)]))
    );
    assert_eq!(metrics[&("p".into(), id.0)].peak_retained_rows, 2);
    let sort = plan.bundle.policies[0]
        .nodes
        .iter_mut()
        .find(|node| node.id == id)
        .unwrap();
    if let LogicalOperator::TopK { keys, .. } = &mut sort.operator {
        keys.push(LogicalSortKey {
            key: LogicalSortKeyKind::Stable {
                alias: "r".into(),
                key: StableKeyIr::Step,
            },
            direction: OrderDirectionIr::Asc,
        });
        keys.push(LogicalSortKey {
            key: LogicalSortKeyKind::Expression {
                expression: LogicalExpr::Binary {
                    op: BinaryOpIr::Divide,
                    left: Box::new(LogicalExpr::Literal {
                        value: LiteralIr::Number(ExactNumberIr {
                            numerator: "1".into(),
                            denominator: "1".into(),
                        }),
                    }),
                    right: Box::new(LogicalExpr::Literal {
                        value: LiteralIr::Number(ExactNumberIr {
                            numerator: "0".into(),
                            denominator: "1".into(),
                        }),
                    }),
                },
            },
            direction: OrderDirectionIr::Asc,
        });
    }
    assert_eq!(
        evaluate_plan(&plan, &data).policies[0].outcome,
        Outcome::Error
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn randomized_exact_queries_have_known_results(values in prop::collection::vec(-1000i64..1000, 0..50), window in 0u64..60) {
        check_exact_queries(&values, window)?;
    }

    #[test]
    fn bounded_top_k_matches_known_sorted_prefix(values in prop::collection::vec(-10i64..10, 0..60), count in 0u64..65, descending in any::<bool>()) {
        check_bounded_top_k(&values, count, descending)?;
    }
}

/// Inputs that proptest once shrank failures to, pinned so they run even if
/// the generators change.
#[test]
fn exact_queries_on_an_empty_history_with_a_zero_step_window() {
    check_exact_queries(&[], 0).unwrap();
}

#[test]
fn top_zero_of_an_empty_history() {
    check_bounded_top_k(&[], 0, false).unwrap();
}

fn check_exact_queries(values: &[i64], window: u64) -> Result<(), TestCaseError> {
    let mut data = input(values.iter().enumerate().map(|(i, n)| event(i as u64, *n)).collect());
    data.event.step = values.len() as u64;
    let first = values.len().saturating_sub(window as usize);
    let expected = &values[first..];
    for mode in [SelectModeIr::All, SelectModeIr::Distinct, SelectModeIr::First, SelectModeIr::Latest, SelectModeIr::Scalar] {
        let value = if mode == SelectModeIr::Scalar { aggregate(AggregateIr::Sum, Some(alias("r", &["args", "n"]))) } else { alias("r", &["args", "n"]) };
        let mut q = query(mode, value);
        q.temporal = Some(TemporalScopeIr::WithinSteps { steps: window });
        let oracle = match mode {
            SelectModeIr::All => Value::Array(expected.iter().map(|n| Value::number(*n)).collect()),
            SelectModeIr::Distinct => {
                let mut unique = Vec::new();
                for n in expected { let value = Value::number(*n); if !unique.contains(&value) { unique.push(value); } }
                Value::Array(unique)
            }
            SelectModeIr::First => expected.first().map(|n| Value::number(*n)).unwrap_or(Value::Missing),
            SelectModeIr::Latest => expected.last().map(|n| Value::number(*n)).unwrap_or(Value::Missing),
            SelectModeIr::Scalar => Value::number(expected.iter().sum::<i64>()),
        };
        prop_assert_eq!(selected(q, &data), Ok(oracle));
    }
    Ok(())
}

fn check_bounded_top_k(values: &[i64], count: u64, descending: bool) -> Result<(), TestCaseError> {
    let mut q = query(SelectModeIr::All, record(vec![("n", alias("r", &["args", "n"])), ("step", alias("r", &["step"]))]));
    q.order_by.push(OrderKeyIr { expr: alias("r", &["args", "n"]), direction: if descending { OrderDirectionIr::Desc } else { OrderDirectionIr::Asc } });
    let p = program(vec![bound("x", q)], vec![demand_all("x")]);
    let data = input(values.iter().enumerate().map(|(step, n)| event(step as u64, *n)).collect());
    let mut plan = build_logical_plan(&p).unwrap();
    let sort = plan.bundle.policies[0].nodes.iter_mut().find(|node| matches!(node.operator, LogicalOperator::Sort { .. })).unwrap();
    let id = sort.id;
    if let LogicalOperator::Sort { input, keys } = sort.operator.clone() {
        sort.operator = LogicalOperator::TopK { input, keys, count };
    }
    let mut expected: Vec<_> = values.iter().copied().enumerate().collect();
    expected.sort_by(|(a_step, a), (b_step, b)| {
        (if descending { b.cmp(a) } else { a.cmp(b) }).then(a_step.cmp(b_step))
    });
    expected.truncate(count as usize);
    let expected = Value::Array(expected.into_iter().map(|(step, n)| Value::record([
        ("n", Value::number(n)), ("step", Value::number(step))])).collect());
    let (actual, metrics) = evaluate_plan_with_metrics(&plan, &data);
    prop_assert_eq!(&actual.policies[0].binding_values["x"], &Ok(expected));
    let stats = &metrics[&("p".into(), id.0)];
    prop_assert_eq!(stats.rows_examined, values.len());
    prop_assert_eq!(stats.key_evaluations, values.len() * 3);
    prop_assert_eq!(stats.peak_retained_rows, values.len().min(count as usize));
    Ok(())
}
