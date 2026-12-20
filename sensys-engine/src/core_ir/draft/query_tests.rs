//! The query planner: shapes it rejects, and the ordering and slots it
//! produces. Semantics are covered by the evaluator suites.
use super::*;

fn num(n: i64) -> CoreExpr {
    CoreExpr::Literal {
        value: LiteralIr::Number(ExactNumberIr {
            numerator: n.to_string(),
            denominator: "1".into(),
        }),
    }
}
fn path(root: PathRoot, segments: &[&str]) -> CoreExpr {
    CoreExpr::Path {
        root,
        segments: segments.iter().map(|s| (*s).into()).collect(),
    }
}
fn alias(name: &str, segments: &[&str]) -> CoreExpr {
    path(PathRoot::Alias(name.into()), segments)
}
fn eq(left: CoreExpr, right: CoreExpr) -> CoreExpr {
    CoreExpr::Binary {
        op: BinaryOpIr::Eq,
        left: Box::new(left),
        right: Box::new(right),
    }
}
fn count() -> CoreExpr {
    aggregate("count", None)
}
fn relation(tool: &str, alias: &str) -> Relation {
    Relation {
        source: Source::Tool {
            tool: tool.into(),
            status: ToolStatus::Completed,
        },
        alias: alias.into(),
        window: None,
    }
}
fn query(mode: SelectMode, value: CoreExpr) -> Query {
    Query {
        mode,
        value,
        from: relation("read", "r"),
        joins: Vec::new(),
        filters: Vec::new(),
        window: None,
        group_by: Vec::new(),
        having: None,
        order_by: Vec::new(),
    }
}
fn array_let(name: &str) -> Let {
    Let {
        name: name.into(),
        root: NodeId(0),
        result_type: TypeIr::Array {
            items: Box::new(TypeIr::Any),
        },
    }
}

fn plan(q: &Query, lets: &[Let]) -> Result<Vec<Node>, String> {
    let mut nodes = Vec::new();
    plan_query(q, lets, &mut nodes)?;
    Ok(nodes)
}
fn rejects(q: &Query, lets: &[Let], message: &str) {
    let error = plan(q, lets).unwrap_err();
    assert!(
        error.contains(message),
        "expected {message:?}, got {error:?}"
    );
}
fn sort_keys(nodes: &[Node]) -> Option<&Vec<SortKey>> {
    nodes.iter().find_map(|n| match &n.op {
        Op::Sort { keys, .. } => Some(keys),
        _ => None,
    })
}
fn group_key(slot: u32, direction: OrderDirectionIr) -> SortKey {
    SortKey {
        key: SortKeyKind::Expr {
            expr: CoreExpr::GroupKey { slot },
        },
        direction,
    }
}

#[test]
fn select_modes_allow_only_their_shapes() {
    rejects(
        &query(SelectMode::Scalar, num(1)),
        &[],
        "scalar SELECT requires a global aggregate",
    );
    let mut grouped_scalar = query(SelectMode::Scalar, count());
    grouped_scalar.group_by.push(alias("r", &["step"]));
    rejects(
        &grouped_scalar,
        &[],
        "scalar SELECT requires a global aggregate",
    );
    let mut latest_from_let = query(SelectMode::Latest, num(1));
    latest_from_let.from = Relation {
        source: Source::Let {
            name: "rows".into(),
        },
        alias: "x".into(),
        window: None,
    };
    rejects(
        &latest_from_let,
        &[array_let("rows")],
        "LATEST requires an ungrouped raw primary stream",
    );
    let mut ordered_latest = query(SelectMode::Latest, num(1));
    ordered_latest.order_by.push(OrderKey {
        expr: num(1),
        direction: OrderDirectionIr::Asc,
    });
    rejects(&ordered_latest, &[], "LATEST requires");
    for mode in [SelectMode::First, SelectMode::All] {
        rejects(
            &query(mode, count()),
            &[],
            "a global aggregate requires scalar SELECT",
        );
    }
    rejects(
        &query(SelectMode::Distinct, count()),
        &[],
        "DISTINCT cannot be grouped or aggregated",
    );
    let mut having = query(SelectMode::All, num(1));
    having.having = Some(eq(num(1), num(1)));
    rejects(&having, &[], "HAVING requires grouping or aggregation");
}

#[test]
fn aggregates_only_in_aggregate_stages() {
    for stage in ["where", "join", "group"] {
        let mut q = query(SelectMode::All, num(1));
        match stage {
            "where" => q.filters.push(eq(count(), num(1))),
            "join" => q.joins.push(Join {
                relation: relation("read", "s"),
                on: eq(count(), num(1)),
            }),
            _ => q.group_by.push(count()),
        }
        rejects(&q, &[], "aggregate used outside an aggregate query stage");
    }
}

#[test]
fn sources_and_windows_are_checked() {
    let mut proposed = query(SelectMode::All, num(1));
    proposed.from.source = Source::Tool {
        tool: "read".into(),
        status: ToolStatus::Proposed,
    };
    rejects(&proposed, &[], "not proposals");
    let mut before = query(SelectMode::All, num(1));
    before.window = Some(Window::Before {
        anchor: alias("r", &["step"]),
    });
    rejects(&before, &[], "exactly `event.step`");
    let from_let = |window| {
        let mut q = query(SelectMode::All, num(1));
        q.from = Relation {
            source: Source::Let {
                name: "rows".into(),
            },
            alias: "x".into(),
            window,
        };
        q
    };
    rejects(&from_let(None), &[], "unknown or forward binding `rows`");
    let scalar = Let {
        result_type: TypeIr::Number,
        ..array_let("rows")
    };
    rejects(&from_let(None), &[scalar], "not relation-valued");
    rejects(
        &from_let(Some(Window::WithinSteps { steps: 1 })),
        &[array_let("rows")],
        "cannot have a temporal scope",
    );
    let mut defaulted = from_let(None);
    defaulted.window = Some(Window::WithinSteps { steps: 1 });
    rejects(
        &defaulted,
        &[array_let("rows")],
        "no raw tool stream to constrain",
    );
}

#[test]
fn rows_are_gone_after_aggregation() {
    for grouped in [false, true] {
        for stage in ["select", "having", "order"] {
            let mut q = query(
                if grouped {
                    SelectMode::All
                } else {
                    SelectMode::Scalar
                },
                count(),
            );
            if grouped {
                q.group_by.push(alias("r", &["args", "currency"]));
            }
            let free = alias("r", &["args", "amount"]);
            match stage {
                "select" => {
                    q.value = CoreExpr::Record {
                        fields: vec![
                            RecordField {
                                name: "count".into(),
                                value: count(),
                            },
                            RecordField {
                                name: "free".into(),
                                value: free,
                            },
                        ],
                    }
                }
                "having" => q.having = Some(eq(free.clone(), free)),
                _ => q.order_by.push(OrderKey {
                    expr: free,
                    direction: OrderDirectionIr::Asc,
                }),
            }
            rejects(&q, &[], "post-aggregate alias `r`");
        }
    }
}

#[test]
fn group_keys_order_grouped_rows_and_compound_keys_stay_whole() {
    let g0 = alias("r", &["args", "customer"]);
    let g1 = alias("r", &["args", "currency"]);
    let mut q = query(SelectMode::First, g0.clone());
    q.group_by = vec![g0.clone(), g1];
    q.order_by.push(OrderKey {
        expr: g0,
        direction: OrderDirectionIr::Desc,
    });
    let nodes = plan(&q, &[]).unwrap();
    assert_eq!(
        sort_keys(&nodes).unwrap(),
        &vec![
            group_key(0, OrderDirectionIr::Desc),
            group_key(1, OrderDirectionIr::Asc)
        ]
    );
    assert!(nodes
        .iter()
        .any(|n| matches!(n.op, Op::Limit { count: 1, .. })));

    // A compound group key is one slot; its parts alone are not keys.
    let compound = CoreExpr::Binary {
        op: BinaryOpIr::Add,
        left: Box::new(alias("r", &["args", "amount"])),
        right: Box::new(path(PathRoot::Environment, &["limit"])),
    };
    let mut q = query(
        SelectMode::All,
        CoreExpr::Array {
            items: vec![compound.clone(), count(), path(PathRoot::Event, &["step"])],
        },
    );
    q.group_by = vec![compound];
    let nodes = plan(&q, &[]).unwrap();
    assert!(nodes.iter().any(|n| matches!(&n.op,
        Op::Project { expr: CoreExpr::Array { items }, .. }
            if items[0] == CoreExpr::GroupKey { slot: 0 } && items[1] == CoreExpr::AggregateValue { slot: 0 })));
    q.value = alias("r", &["args", "amount"]);
    rejects(&q, &[], "post-aggregate alias");
}

#[test]
fn aggregation_orders_only_by_group_slots() {
    let global = plan(&query(SelectMode::Scalar, count()), &[]).unwrap();
    assert!(
        sort_keys(&global).is_none(),
        "a global aggregate has one row"
    );
    let mut grouped = query(SelectMode::All, alias("r", &["args", "currency"]));
    grouped.group_by.push(alias("r", &["args", "currency"]));
    assert_eq!(
        sort_keys(&plan(&grouped, &[]).unwrap()).unwrap(),
        &vec![group_key(0, OrderDirectionIr::Asc)]
    );
}

#[test]
fn repeated_aggregates_share_a_slot() {
    let sum = aggregate("sum", Some(alias("r", &["args", "n"])));
    let mut q = query(
        SelectMode::Scalar,
        CoreExpr::Array {
            items: vec![sum.clone(), count(), sum.clone()],
        },
    );
    q.having = Some(eq(sum, num(0)));
    let nodes = plan(&q, &[]).unwrap();
    let calls = nodes
        .iter()
        .find_map(|n| match &n.op {
            Op::Aggregate { aggregates, .. } => Some(aggregates),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|c| c.function.as_str())
            .collect::<Vec<_>>(),
        ["sum", "count"]
    );
}

#[test]
fn latest_orders_every_stream_newest_first_with_id_tie_breaks() {
    let mut q = query(SelectMode::Latest, alias("r", &["step"]));
    q.joins.push(Join {
        relation: relation("other", "s"),
        on: eq(alias("r", &["step"]), alias("s", &["step"])),
    });
    let nodes = plan(&q, &[]).unwrap();
    let key = |key, direction| SortKey { key, direction };
    assert_eq!(
        sort_keys(&nodes).unwrap(),
        &vec![
            key(
                SortKeyKind::EventStep { alias: "r".into() },
                OrderDirectionIr::Desc
            ),
            key(
                SortKeyKind::EventId { alias: "r".into() },
                OrderDirectionIr::Asc
            ),
            key(
                SortKeyKind::EventStep { alias: "s".into() },
                OrderDirectionIr::Desc
            ),
            key(
                SortKeyKind::EventId { alias: "s".into() },
                OrderDirectionIr::Asc
            ),
        ]
    );
    // A query window applies to both streams.
    q.window = Some(Window::WithinSteps { steps: 3 });
    let nodes = plan(&q, &[]).unwrap();
    let windows = nodes
        .iter()
        .filter(|n| {
            matches!(
                &n.op,
                Op::Scan {
                    window: Some(_),
                    ..
                }
            )
        })
        .count();
    assert_eq!(windows, 2);
}
