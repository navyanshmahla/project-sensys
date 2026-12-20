use super::{derive, ir::*, test_support::*, validate::validate, weights::ZSet};
use crate::optimizer::reference::{Exact, Fault, Value};
use crate::logical_plan::ir::{AggregateIr, HistoricalStatusIr};
use num_bigint::BigInt;
use crate::core_ir::tests::oracle::{evaluate_core, evaluate_core_let};
use proptest::prelude::*;

fn f(name: &str, width: usize, output: FunctionOutput) -> Function {
    Function {
        name: name.into(),
        input_width: width,
        output,
        effect: Effect::Total,
        context_dependent: false,
    }
}
fn scan(name: &str, width: usize) -> Operator {
    Operator::Scan {
        stream: name.into(),
        status: HistoricalStatusIr::Completed,
        width,
    }
}
fn graph(nodes: Vec<Operator>) -> Graph {
    let root = NodeId(nodes.len() - 1);
    Graph {
        nodes,
        roots: vec![root],
    }
}
fn changes(name: &str, rows: Vec<(Row, i64)>) -> Sources {
    Sources::from([(
        stream(name, HistoricalStatusIr::Completed),
        Rows::from_changes(rows.into_iter().map(|(r, w)| (r, BigInt::from(w)))),
    )])
}
fn funcs() -> Functions {
    let mut out = Functions::default();
    out.insert("positive", |r, _| {
        Ok(vec![Value::Boolean(number(&r[0])? > &Exact::integer(0))])
    });
    out.insert("identity", |r, _| Ok(r.to_vec()));
    out.insert("first", |r, _| Ok(vec![r[0].clone()]));
    out.insert("second", |r, _| Ok(vec![r[1].clone()]));
    out.insert("empty", |_, _| Ok(vec![]));
    out.insert("equal", |r, _| Ok(vec![Value::Boolean(r[0] == r[1])]));
    out.insert("yes", |_, _| Ok(vec![Value::Boolean(true)]));
    out.insert("zero", |_, _| Ok(vec![Value::number(0)]));
    out.insert("inverse", |r, _| {
        let n = number(&r[0])?;
        Ok(vec![Value::Number(Exact::new(
            n.denominator().clone(),
            n.numerator().clone(),
        )?)])
    });
    out.insert("dynamic", |r, ctx| {
        Ok(vec![Value::Boolean(
            r[0] == *ctx.parameters.get("customer").unwrap_or(&Value::Missing),
        )])
    });
    out.insert("fail", |_, _| Err(error("forced error")));
    out
}
fn assert_reads(engine: &mut Incremental) {
    let source = engine.program.source.clone();
    let sources = engine.new.clone();
    let context = engine.context.clone();
    let functions = engine.functions.clone();
    let mut oracle = Snapshot::new(&source, &sources, &context, &functions);
    for id in 0..source.nodes.len() {
        for demand in [Demand::Presence, Demand::Value] {
            let expected = oracle.read(NodeId(id), demand);
            assert_eq!(
                engine.read(NodeId(id), demand),
                expected,
                "node {id} demand {demand:?}"
            );
            assert_eq!(
                engine.transition(NodeId(id), demand).reconstruct(),
                expected,
                "output reconstruction at node {id} demand {demand:?}"
            );
        }
    }
}

#[test]
fn weights_are_exact_consolidated_and_retractions_atomic() {
    let huge = BigInt::from(1u8) << 200;
    let old = ZSet::from_changes([("a", huge), ("b", BigInt::from(1))]);
    let cancel = ZSet::from_changes([("a", BigInt::from(-3)), ("a", BigInt::from(3))]);
    assert_eq!(cancel.iter().count(), 0);
    assert_eq!(old.applied(&cancel).unwrap(), old);
    assert!(old
        .applied(&ZSet::from_changes([("b", BigInt::from(-2))]))
        .is_err());
    assert_eq!(old.weight(&"b"), BigInt::from(1));
    let empty = old.applied(&old.negate()).unwrap();
    assert!(empty.iter().next().is_none());
}

#[test]
fn every_existing_operator_has_a_formula_and_demand_contract() {
    let source = graph(vec![
        scan("a", 2),
        Operator::TemporalFilter {
            input: NodeId(0),
            step_column: 0,
            time_column: 1,
            scope: Scope::Before,
        },
        Operator::Project {
            input: NodeId(0),
            projection: f("first", 2, FunctionOutput::Tuple(1)),
        },
        Operator::Filter {
            input: NodeId(2),
            predicate: f("positive", 1, FunctionOutput::Predicate),
        },
        Operator::Join {
            left: NodeId(2),
            right: NodeId(3),
            predicate: f("equal", 2, FunctionOutput::Predicate),
        },
        Operator::Aggregate {
            input: NodeId(2),
            keys: f("empty", 1, FunctionOutput::Tuple(0)),
            reductions: vec![Reduction {
                function: AggregateIr::Sum,
                argument: Some(f("first", 1, FunctionOutput::Number)),
            }],
        },
        Operator::Sort {
            input: NodeId(2),
            keys: f("first", 1, FunctionOutput::Tuple(1)),
            descending: vec![true],
        },
        Operator::Limit {
            input: NodeId(6),
            count: 1,
        },
        Operator::TopK {
            input: NodeId(2),
            keys: f("first", 1, FunctionOutput::Tuple(1)),
            descending: vec![true],
            count: 1,
        },
        Operator::Distinct { input: NodeId(2) },
        Operator::Materialize {
            input: NodeId(9),
            mode: Mode::Array,
        },
        Operator::BindingRef { input: NodeId(10) },
    ]);
    let p = derive(&source).unwrap();
    validate(&p).unwrap();
    assert_eq!(p.formulas.len(), 12);
    assert!(
        matches!(p.formulas[4].recipe, Recipe::Equation(Equation::Add(ref terms)) if terms.len() == 3)
    );
    let mut e = Incremental::new(p, funcs()).unwrap();
    e.update(
        changes(
            "a",
            vec![(
                Row::new(1, vec![Value::number(1), Value::Timestamp(0.into())]),
                1,
            )],
        ),
        Context {
            step: 2,
            ..Context::default()
        },
    )
    .unwrap();
    assert_reads(&mut e);
}

#[test]
fn validator_rejects_cycles_shapes_contracts_and_formula_tampering() {
    let cases = [
        graph(vec![Operator::Limit {
            input: NodeId(0),
            count: 1,
        }]),
        graph(vec![
            scan("a", 1),
            Operator::Filter {
                input: NodeId(0),
                predicate: f("first", 1, FunctionOutput::Tuple(1)),
            },
        ]),
        graph(vec![
            scan("a", 1),
            Operator::Project {
                input: NodeId(0),
                projection: f("identity", 2, FunctionOutput::Tuple(2)),
            },
        ]),
        graph(vec![
            scan("a", 1),
            Operator::BindingRef { input: NodeId(0) },
        ]),
        graph(vec![
            scan("a", 2),
            Operator::Materialize {
                input: NodeId(0),
                mode: Mode::Array,
            },
        ]),
        graph(vec![
            scan("a", 1),
            Operator::TemporalFilter {
                input: NodeId(0),
                step_column: 1,
                time_column: 0,
                scope: Scope::Before,
            },
        ]),
        graph(vec![
            scan("a", 1),
            Operator::Aggregate {
                input: NodeId(0),
                keys: f("empty", 1, FunctionOutput::Tuple(0)),
                reductions: vec![Reduction {
                    function: AggregateIr::Sum,
                    argument: None,
                }],
            },
        ]),
    ];
    for g in cases {
        assert!(derive(&g).is_err());
    }
    let mut p = derive(&graph(vec![scan("a", 1)])).unwrap();
    p.formulas[0].recipe = Recipe::Equation(Equation::Input {
        port: 999,
        version: Version::Delta,
    });
    assert!(validate(&p).is_err());
    let mut g = graph(vec![scan("a", 1)]);
    g.roots.push(NodeId(99));
    assert!(derive(&g).is_err());
}

#[test]
fn simultaneous_join_changes_count_cross_term_once_and_preserve_duplicates() {
    let g = graph(vec![
        scan("a", 1),
        scan("b", 1),
        Operator::Join {
            left: NodeId(0),
            right: NodeId(1),
            predicate: f("equal", 2, FunctionOutput::Predicate),
        },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
    let mut change = changes("a", vec![(Row::new(1, vec![Value::number(7)]), 2)]);
    change.extend(changes("b", vec![(Row::new(2, vec![Value::number(7)]), 3)]));
    e.update(change, Context::default()).unwrap();
    assert_reads(&mut e);
    let Data::Rows(rows) = e.read(NodeId(2), Demand::Value).unwrap() else {
        panic!()
    };
    assert_eq!(rows.iter().map(|(_, w)| w).sum::<BigInt>(), BigInt::from(6));
    let mut change = changes("a", vec![(Row::new(1, vec![Value::number(7)]), -1)]);
    change.extend(changes("b", vec![(Row::new(3, vec![Value::number(7)]), 1)]));
    e.update(change, Context::default()).unwrap();
    assert_reads(&mut e);
}

#[test]
fn grouped_aggregates_preserve_zero_groups_and_extrema_replacements() {
    for functions in [
        vec![AggregateIr::Count, AggregateIr::Sum],
        vec![
            AggregateIr::Count,
            AggregateIr::Sum,
            AggregateIr::Min,
            AggregateIr::Max,
        ],
    ] {
        let g = graph(vec![
            scan("a", 2),
            Operator::Aggregate {
                input: NodeId(0),
                keys: f("first", 2, FunctionOutput::Tuple(1)),
                reductions: functions
                    .into_iter()
                    .map(|function| Reduction {
                        function,
                        argument: (function != AggregateIr::Count)
                            .then(|| f("second", 2, FunctionOutput::Number)),
                    })
                    .collect(),
            },
        ]);
        let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
        let row1 = Row::new(1, vec![Value::String("A".into()), Value::number(5)]);
        let row2 = Row::new(2, vec![Value::String("A".into()), Value::number(-5)]);
        for change in [
            vec![(row1.clone(), 1), (row2.clone(), 1)],
            vec![(row1, -1)],
            vec![(row2, -1)],
        ] {
            e.update(changes("a", change), Context::default()).unwrap();
            assert_reads(&mut e);
        }
    }
}

#[test]
fn global_empty_aggregate_identities_and_fractional_sums() {
    let g = graph(vec![
        scan("a", 1),
        Operator::Aggregate {
            input: NodeId(0),
            keys: f("empty", 1, FunctionOutput::Tuple(0)),
            reductions: [
                AggregateIr::Count,
                AggregateIr::Sum,
                AggregateIr::Min,
                AggregateIr::Max,
            ]
            .into_iter()
            .map(|function| Reduction {
                function,
                argument: (function != AggregateIr::Count)
                    .then(|| f("first", 1, FunctionOutput::Number)),
            })
            .collect(),
        },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
    assert_reads(&mut e);
    let Data::Rows(empty) = e.read(NodeId(1), Demand::Value).unwrap() else {
        panic!()
    };
    assert_eq!(
        empty.iter().next().unwrap().0.values,
        vec![
            Value::number(0),
            Value::number(0),
            Value::Missing,
            Value::Missing
        ]
    );
    let row = Row::new(1, vec![Value::Number(Exact::new(1, 3).unwrap())]);
    e.update(changes("a", vec![(row.clone(), 3)]), Context::default())
        .unwrap();
    assert_reads(&mut e);
    let Data::Rows(out) = e.read(NodeId(1), Demand::Value).unwrap() else {
        panic!()
    };
    assert_eq!(out.iter().next().unwrap().0.values[1], Value::number(1));
    e.update(changes("a", vec![(row, -3)]), Context::default())
        .unwrap();
    assert_reads(&mut e);
}

#[test]
fn distinct_replaces_first_representative_without_losing_membership() {
    let g = graph(vec![
        scan("a", 1),
        Operator::Project {
            input: NodeId(0),
            projection: f("zero", 1, FunctionOutput::Tuple(1)),
        },
        Operator::Distinct { input: NodeId(1) },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
    let a = Row::new(1, vec![Value::number(10)]);
    let b = Row::new(2, vec![Value::number(20)]);
    e.update(
        changes("a", vec![(a.clone(), 1), (b, 1)]),
        Context::default(),
    )
    .unwrap();
    assert_reads(&mut e);
    let old = e.read(NodeId(2), Demand::Value).unwrap();
    e.update(changes("a", vec![(a, -1)]), Context::default())
        .unwrap();
    assert_reads(&mut e);
    let Data::Rows(new) = e.read(NodeId(2), Demand::Value).unwrap() else {
        panic!()
    };
    assert_eq!(new.iter().next().unwrap().0.identity, vec![2]);
    assert_ne!(Data::Rows(new), old);
}

#[test]
fn temporal_reads_change_without_history_appends_and_include_exact_boundaries() {
    for scope in [
        Scope::Before,
        Scope::WithinSteps(2),
        Scope::WithinTime(10.into()),
    ] {
        let g = graph(vec![
            scan("a", 2),
            Operator::TemporalFilter {
                input: NodeId(0),
                step_column: 0,
                time_column: 1,
                scope,
            },
        ]);
        let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
        let data = (1..=3)
            .map(|n| {
                (
                    Row::new(
                        n,
                        vec![Value::number(n), Value::Timestamp(BigInt::from(n * 10))],
                    ),
                    1,
                )
            })
            .collect();
        e.update(
            changes("a", data),
            Context {
                step: 4,
                time: 30.into(),
                ..Context::default()
            },
        )
        .unwrap();
        assert_reads(&mut e);
        for (step, time) in [(5, 41), (4, 20), (3, 30)] {
            e.update(
                Sources::new(),
                Context {
                    step,
                    time: time.into(),
                    ..Context::default()
                },
            )
            .unwrap();
            assert_reads(&mut e);
        }
    }
}

#[test]
fn time_widths_are_exact_and_negative_windows_are_rejected() {
    let huge: BigInt = BigInt::from(1u8) << 150;
    let g = graph(vec![
        scan("a", 2),
        Operator::TemporalFilter {
            input: NodeId(0),
            step_column: 0,
            time_column: 1,
            scope: Scope::WithinTime(huge.clone()),
        },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
    e.update(
        changes(
            "a",
            vec![(
                Row::new(1, vec![Value::number(1), Value::Timestamp(0.into())]),
                1,
            )],
        ),
        Context {
            step: 2,
            time: huge.clone(),
            ..Context::default()
        },
    )
    .unwrap();
    assert_eq!(
        e.read(NodeId(1), Demand::Presence),
        Ok(Data::Presence(true))
    );
    e.update(
        Sources::new(),
        Context {
            step: 2,
            time: huge + 1,
            ..Context::default()
        },
    )
    .unwrap();
    assert_eq!(
        e.read(NodeId(1), Demand::Presence),
        Ok(Data::Presence(false))
    );
    assert_reads(&mut e);
    let bad = graph(vec![
        scan("a", 2),
        Operator::TemporalFilter {
            input: NodeId(0),
            step_column: 0,
            time_column: 1,
            scope: Scope::WithinTime((-1).into()),
        },
    ]);
    assert!(derive(&bad).is_err());
    assert!(derive(&graph(vec![scan("a", 1), scan("a", 2)])).is_err());
}

#[test]
fn lazy_presence_and_value_faults_remain_independent_in_both_read_orders() {
    let mut inverse = f("inverse", 1, FunctionOutput::Tuple(1));
    inverse.effect = Effect::MayFault;
    let g = graph(vec![
        scan("a", 1),
        Operator::Project {
            input: NodeId(0),
            projection: inverse,
        },
        Operator::Materialize {
            input: NodeId(1),
            mode: Mode::Array,
        },
    ]);
    for order in [
        [Demand::Presence, Demand::Value],
        [Demand::Value, Demand::Presence],
    ] {
        let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
        e.update(
            changes("a", vec![(Row::new(1, vec![Value::number(0)]), 1)]),
            Context::default(),
        )
        .unwrap();
        assert!(e.calls.is_empty());
        let guarded = Observation::And(
            Box::new(Observation::Bool(false)),
            Box::new(Observation::Read(NodeId(2), Demand::Value)),
        );
        assert!(!guarded.evaluate(&mut |n, d| e.read(n, d)).unwrap());
        assert!(e.calls.is_empty());
        for demand in order {
            let actual = e.read(NodeId(2), demand);
            if demand == Demand::Presence {
                assert_eq!(actual, Ok(Data::Presence(true)));
            } else {
                assert_eq!(actual, Err(error("division by zero")));
            }
        }
        assert_reads(&mut e);
    }
}

#[test]
fn demanded_filter_faults_and_discarded_sort_key_faults_are_not_hidden() {
    let mut fail = f("fail", 1, FunctionOutput::Predicate);
    fail.effect = Effect::MayFault;
    let g = graph(vec![
        scan("a", 1),
        Operator::Filter {
            input: NodeId(0),
            predicate: fail,
        },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
    e.update(
        changes("a", vec![(Row::new(1, vec![Value::number(0)]), 1)]),
        Context::default(),
    )
    .unwrap();
    assert_eq!(
        e.read(NodeId(1), Demand::Presence),
        Err(error("forced error"))
    );
    let mut key = f("inverse", 1, FunctionOutput::Tuple(1));
    key.effect = Effect::MayFault;
    let g = graph(vec![
        scan("a", 1),
        Operator::TopK {
            input: NodeId(0),
            keys: key,
            descending: vec![false],
            count: 1,
        },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
    e.update(
        changes(
            "a",
            vec![
                (Row::new(1, vec![Value::number(1)]), 1),
                (Row::new(2, vec![Value::number(0)]), 1),
            ],
        ),
        Context::default(),
    )
    .unwrap();
    assert_eq!(
        e.read(NodeId(1), Demand::Presence),
        Ok(Data::Presence(true))
    );
    assert_eq!(
        e.read(NodeId(1), Demand::Value),
        Err(error("division by zero"))
    );
    assert_reads(&mut e);
}

#[test]
fn missing_null_and_context_changes_do_not_reuse_stale_faults() {
    let mut functions = funcs();
    functions.insert("parameter", |_, ctx| {
        Ok(vec![ctx
            .parameters
            .get("x")
            .cloned()
            .unwrap_or(Value::Missing)])
    });
    let mut projection = f("parameter", 1, FunctionOutput::Tuple(1));
    projection.context_dependent = true;
    let g = graph(vec![
        scan("a", 1),
        Operator::Project {
            input: NodeId(0),
            projection,
        },
        Operator::Materialize {
            input: NodeId(1),
            mode: Mode::Scalar,
        },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), functions).unwrap();
    e.update(
        changes("a", vec![(Row::new(1, vec![Value::number(1)]), 1)]),
        Context::default(),
    )
    .unwrap();
    assert_eq!(
        e.read(NodeId(2), Demand::Presence),
        Ok(Data::Presence(false))
    );
    let ctx = Context {
        parameters: [("x".into(), Value::Null)].into(),
        ..Context::default()
    };
    e.update(Sources::new(), ctx).unwrap();
    assert_eq!(
        e.read(NodeId(2), Demand::Presence),
        Ok(Data::Presence(true))
    );
    assert_reads(&mut e);
}

#[test]
fn failed_stream_is_separate_and_invalid_batch_does_not_commit() {
    let g = graph(vec![Operator::Scan {
        stream: "a".into(),
        status: HistoricalStatusIr::Failed,
        width: 1,
    }]);
    let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
    assert!(e
        .update(
            changes("a", vec![(Row::new(1, vec![Value::number(1)]), 1)]),
            Context::default()
        )
        .is_err());
    assert!(e.new.is_empty());
    let key = stream("a", HistoricalStatusIr::Failed);
    let row = Row::new(1, vec![Value::number(1)]);
    e.update(
        Sources::from([(key.clone(), bag([row.clone()]))]),
        Context::default(),
    )
    .unwrap();
    let saved = e.new.clone();
    assert!(e
        .update(
            Sources::from([(key, Rows::from_changes([(row, (-2).into())]))]),
            Context::default()
        )
        .is_err());
    assert_eq!(saved, e.new);
}

#[test]
fn scalar_faults_are_replaced_not_subtracted_and_can_recover() {
    let mut inverse = f("inverse", 1, FunctionOutput::Tuple(1));
    inverse.effect = Effect::MayFault;
    let mut e = Incremental::new(
        derive(&graph(vec![
            scan("a", 1),
            Operator::Project {
                input: NodeId(0),
                projection: inverse,
            },
            Operator::Materialize {
                input: NodeId(1),
                mode: Mode::Scalar,
            },
        ]))
        .unwrap(),
        funcs(),
    )
    .unwrap();
    let bad = Row::new(1, vec![Value::number(0)]);
    e.update(changes("a", vec![(bad.clone(), 1)]), Context::default())
        .unwrap();
    assert_eq!(
        e.read(NodeId(2), Demand::Value),
        Err(error("division by zero"))
    );
    e.update(
        changes(
            "a",
            vec![(bad, -1), (Row::new(2, vec![Value::number(2)]), 1)],
        ),
        Context::default(),
    )
    .unwrap();
    let change = e.transition(NodeId(2), Demand::Value);
    assert!(matches!(
        &change,
        ObservationChange::Replacement {
            old: Err(Fault::Error(_)),
            new: Ok(Data::Value(_))
        }
    ));
    assert_eq!(
        change.reconstruct(),
        Ok(Data::Value(Value::Number(Exact::new(1, 2).unwrap())))
    );
    assert_reads(&mut e);
}

#[test]
fn total_quantifiers_are_derived_from_filter_count_and_comparison() {
    for kind in ["exists", "none", "all"] {
        let mut functions = funcs();
        functions.insert("qualify", move |r, _| {
            let value = number(&r[0])? > &Exact::integer(0);
            Ok(vec![Value::Boolean(if kind == "all" {
                !value
            } else {
                value
            })])
        });
        functions.insert("judge", move |r, _| {
            let positive = number(&r[0])? > &Exact::integer(0);
            Ok(vec![Value::Boolean(if kind == "exists" {
                positive
            } else {
                !positive
            })])
        });
        let g = graph(vec![
            scan("a", 1),
            Operator::Filter {
                input: NodeId(0),
                predicate: f("qualify", 1, FunctionOutput::Predicate),
            },
            Operator::Aggregate {
                input: NodeId(1),
                keys: f("empty", 1, FunctionOutput::Tuple(0)),
                reductions: vec![Reduction {
                    function: AggregateIr::Count,
                    argument: None,
                }],
            },
            Operator::Project {
                input: NodeId(2),
                projection: f("judge", 1, FunctionOutput::Tuple(1)),
            },
            Operator::Materialize {
                input: NodeId(3),
                mode: Mode::Scalar,
            },
        ]);
        let mut e = Incremental::new(derive(&g).unwrap(), functions).unwrap();
        for values in [vec![], vec![3], vec![3, -1], vec![-1]] {
            let new = bag(values
                .iter()
                .enumerate()
                .map(|(i, v)| Row::new(i as u64, vec![Value::number(*v)])));
            let old = e
                .new
                .get(&stream("a", HistoricalStatusIr::Completed))
                .cloned()
                .unwrap_or_default();
            e.update(
                Sources::from([(
                    stream("a", HistoricalStatusIr::Completed),
                    new.difference(&old),
                )]),
                Context::default(),
            )
            .unwrap();
            let answer = match kind {
                "exists" => values.iter().any(|n| *n > 0),
                "none" => !values.iter().any(|n| *n > 0),
                _ => values.iter().all(|n| *n > 0),
            };
            assert_eq!(
                e.read(NodeId(4), Demand::Value),
                Ok(Data::Value(Value::Boolean(answer)))
            );
            assert_reads(&mut e);
        }
    }
}

#[test]
fn proposal_reads_invalidate_only_context_dependent_caches() {
    let mut predicate = f("dynamic", 1, FunctionOutput::Predicate);
    predicate.context_dependent = true;
    let g = graph(vec![
        scan("a", 1),
        Operator::Project {
            input: NodeId(0),
            projection: f("identity", 1, FunctionOutput::Tuple(1)),
        },
        Operator::Filter {
            input: NodeId(1),
            predicate,
        },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
    e.update(
        changes(
            "a",
            vec![
                (Row::new(1, vec![Value::number(1)]), 1),
                (Row::new(2, vec![Value::number(2)]), 1),
            ],
        ),
        Context {
            parameters: [("customer".into(), Value::number(1))].into(),
            ..Context::default()
        },
    )
    .unwrap();
    let before = e.read(NodeId(2), Demand::Value).unwrap();
    e.calls.clear();
    e.update(
        Sources::new(),
        Context {
            parameters: [("customer".into(), Value::number(2))].into(),
            ..Context::default()
        },
    )
    .unwrap();
    let after = e.read(NodeId(2), Demand::Value).unwrap();
    assert_ne!(before, after);
    assert!(!e.calls.iter().any(|name| name == "identity"));
    assert_reads(&mut e);
}

#[test]
fn missing_and_error_precedence_follows_input_order_and_guards() {
    let mut functions = funcs();
    functions.insert("guarded", |r, _| {
        // FALSE && fallible_value does not evaluate the RHS.
        if !truth(&r[0])? {
            return Ok(vec![Value::Boolean(false)]);
        }
        Ok(vec![Value::Boolean(number(&r[1])? > &Exact::integer(0))])
    });
    let mut predicate = f("guarded", 2, FunctionOutput::Predicate);
    predicate.effect = Effect::MayFault;
    let g = graph(vec![
        scan("a", 2),
        Operator::Filter {
            input: NodeId(0),
            predicate,
        },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), functions).unwrap();
    e.update(
        changes(
            "a",
            vec![(Row::new(1, vec![Value::Boolean(false), Value::Missing]), 1)],
        ),
        Context::default(),
    )
    .unwrap();
    assert_eq!(
        e.read(NodeId(1), Demand::Presence),
        Ok(Data::Presence(false))
    );
    e.update(
        changes(
            "a",
            vec![
                (Row::new(2, vec![Value::Boolean(true), Value::Missing]), 1),
                (Row::new(3, vec![Value::Boolean(true), Value::Null]), 1),
            ],
        ),
        Context::default(),
    )
    .unwrap();
    assert_eq!(e.read(NodeId(1), Demand::Value), Err(Fault::Missing));
    e.update(
        changes(
            "a",
            vec![(Row::new(2, vec![Value::Boolean(true), Value::Missing]), -1)],
        ),
        Context::default(),
    )
    .unwrap();
    assert_eq!(
        e.read(NodeId(1), Demand::Value),
        Err(error("expected number"))
    );
    assert_reads(&mut e);
}

#[test]
fn empty_join_left_does_not_hide_a_demanded_right_fault() {
    let mut bad = f("fail", 1, FunctionOutput::Tuple(1));
    bad.effect = Effect::MayFault;
    let g = graph(vec![
        scan("a", 1),
        scan("b", 1),
        Operator::Project {
            input: NodeId(1),
            projection: bad,
        },
        Operator::Join {
            left: NodeId(0),
            right: NodeId(2),
            predicate: f("yes", 2, FunctionOutput::Predicate),
        },
    ]);
    let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
    e.update(
        changes("b", vec![(Row::new(1, vec![Value::number(7)]), 1)]),
        Context::default(),
    )
    .unwrap();
    assert_eq!(
        e.read(NodeId(3), Demand::Presence),
        Err(error("forced error"))
    );
    assert_reads(&mut e);
}

#[test]
fn quantifiers_and_boolean_observations_short_circuit_in_sequence_order() {
    use crate::core_ir::ir::CollectionQuantifierIr::{All, Any, None};
    let mut e = Incremental::new(
        derive(&graph(vec![
            scan("a", 1),
            Operator::Materialize {
                input: NodeId(0),
                mode: Mode::Array,
            },
        ]))
        .unwrap(),
        funcs(),
    )
    .unwrap();
    let read = |kind| Observation::Quantify {
        node: NodeId(1),
        kind,
        predicate: truth,
    };
    assert!(read(All).evaluate(&mut |n, d| e.read(n, d)).unwrap());
    assert!(!read(Any).evaluate(&mut |n, d| e.read(n, d)).unwrap());
    assert!(read(None).evaluate(&mut |n, d| e.read(n, d)).unwrap());
    let good = Row::new(1, vec![Value::Boolean(true)]);
    let missing = Row::new(2, vec![Value::Missing]);
    e.update(
        changes("a", vec![(good, 1), (missing, 1)]),
        Context::default(),
    )
    .unwrap();
    assert!(read(Any).evaluate(&mut |n, d| e.read(n, d)).unwrap());
    assert!(!read(None).evaluate(&mut |n, d| e.read(n, d)).unwrap());
    assert_eq!(
        read(All).evaluate(&mut |n, d| e.read(n, d)),
        Err(Fault::Missing)
    );
    let expression = Observation::Or(
        Box::new(Observation::Bool(true)),
        Box::new(Observation::Read(NodeId(999), Demand::Value)),
    );
    assert!(expression.evaluate(&mut |n, d| e.read(n, d)).unwrap());
}

#[test]
fn hand_built_formulas_match_existing_binding_oracle() {
    use crate::optimizer::reference::{
        Event, EventStatus, Input,
    };
    for query in [
        "ALL r.args.amount",
        "DISTINCT r.args.amount",
        "LATEST r.args.amount",
        "FIRST r.args.amount",
        "SUM(r.args.amount)",
        "COUNT()",
        "MIN(r.args.amount)",
        "MAX(r.args.amount)",
        "ALL 1 / r.args.amount",
    ] {
        let source = format!("SENSYS 1 TOOL observe {{ ARGS {{ amount: number? }} RESULT {{}} }} TOOL pay {{ ARGS {{}} RESULT {{}} }} POLICY p {{ WHEN pay.PROPOSED LET x = SELECT {query} FROM observe.COMPLETED AS r REQUIRE x EXISTS ON PASS ALLOW ON FAIL BLOCK ON MISSING BLOCK ON ERROR BLOCK }}");
        let ir = crate::frontend::compile_sensys_core(
            &source,
            crate::LoweringContext {
                policy_bundle_id: "algebra".into(),
                version: "2".into(),
                environment_id: "test".into(),
            },
        )
        .unwrap();
        let mut nodes = vec![scan("observe", 2)];
        let aggregate = if query.starts_with("SUM") {
            Some(AggregateIr::Sum)
        } else if query.starts_with("COUNT") {
            Some(AggregateIr::Count)
        } else if query.starts_with("MIN") {
            Some(AggregateIr::Min)
        } else if query.starts_with("MAX") {
            Some(AggregateIr::Max)
        } else {
            None
        };
        let mode;
        if let Some(function) = aggregate {
            let mut arg = f("first", 2, FunctionOutput::Number);
            arg.effect = Effect::MayFault;
            nodes.push(Operator::Aggregate {
                input: NodeId(0),
                keys: f("empty", 2, FunctionOutput::Tuple(0)),
                reductions: vec![Reduction {
                    function,
                    argument: (function != AggregateIr::Count).then_some(arg),
                }],
            });
            mode = Mode::Scalar;
        } else {
            if query.starts_with("LATEST") {
                nodes.push(Operator::TopK {
                    input: NodeId(0),
                    keys: f("second", 2, FunctionOutput::Tuple(1)),
                    descending: vec![true],
                    count: 1,
                });
                mode = Mode::OptionalSingle;
            } else if query.starts_with("FIRST") {
                nodes.push(Operator::Limit {
                    input: NodeId(0),
                    count: 1,
                });
                mode = Mode::OptionalSingle;
            } else {
                mode = Mode::Array;
            }
            let mut projection = f(
                if query.contains("1 /") {
                    "inverse"
                } else {
                    "first"
                },
                2,
                FunctionOutput::Tuple(1),
            );
            if query.contains("1 /") {
                projection.effect = Effect::MayFault;
            }
            nodes.push(Operator::Project {
                input: NodeId(nodes.len() - 1),
                projection,
            });
            if query.starts_with("DISTINCT") {
                nodes.push(Operator::Distinct {
                    input: NodeId(nodes.len() - 1),
                });
            }
        }
        nodes.push(Operator::Materialize {
            input: NodeId(nodes.len() - 1),
            mode,
        });
        let g = graph(nodes);
        let root = g.roots[0];
        let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
        let event = |id: u64, amount: Value, status| Event {
            tool: if status == EventStatus::Proposed {
                "pay"
            } else {
                "observe"
            }
            .into(),
            status,
            step: id,
            timestamp: id.into(),
            tool_call_id: format!("call_{id}"),
            payload: [(
                "args".into(),
                if amount == Value::Missing {
                    Value::record([])
                } else {
                    Value::record([("amount", amount)])
                },
            )]
            .into(),
        };
        let mut input = Input {
            event: event(100, Value::Missing, EventStatus::Proposed),
            history: vec![],
            environment: Value::record([]),
        };
        assert_eq!(
            e.read(root, Demand::Value).and_then(Data::value),
            evaluate_core_let(&ir, 0, &input, "x").value,
            "{query}: empty"
        );
        for (i, value) in [
            Value::number(2),
            Value::number(2),
            Value::number(0),
            Value::Missing,
        ]
        .into_iter()
        .enumerate()
        {
            let id = i as u64 + 1;
            input
                .history
                .push(event(id, value.clone(), EventStatus::Completed));
            e.update(
                changes(
                    "observe",
                    vec![(Row::new(id, vec![value, Value::number(id)]), 1)],
                ),
                Context {
                    step: 100,
                    ..Context::default()
                },
            )
            .unwrap();
            assert_eq!(
                e.read(root, Demand::Value).and_then(Data::value),
                evaluate_core_let(&ir, 0, &input, "x").value,
                "{query}: prefix {id}"
            );
            let reference = evaluate_core(&ir, &input);
            assert_eq!(
                e.read(root, Demand::Presence),
                reference.policies[0].binding_presence["x"]
                    .clone()
                    .map(Data::Presence),
                "{query}: presence after value at prefix {id}"
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    #[test]
    fn generated_batches_match_recomputation(values in prop::collection::vec(-5i64..6, 0..18), k in 0u64..5) {
        let g = graph(vec![
            scan("a", 1),
            Operator::Filter { input: NodeId(0), predicate: f("positive", 1, FunctionOutput::Predicate) },
            Operator::Project { input: NodeId(1), projection: f("identity", 1, FunctionOutput::Tuple(1)) },
            Operator::Distinct { input: NodeId(2) },
            Operator::TopK { input: NodeId(3), keys: f("first", 1, FunctionOutput::Tuple(1)), descending: vec![true], count: k },
            Operator::Materialize { input: NodeId(4), mode: Mode::Array },
            Operator::Aggregate { input: NodeId(2), keys: f("empty", 1, FunctionOutput::Tuple(0)), reductions: vec![Reduction { function: AggregateIr::Sum, argument: Some(f("first", 1, FunctionOutput::Number)) }] },
        ]);
        let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
        for (i, value) in values.iter().enumerate() {
            e.update(changes("a", vec![(Row::new(i as u64, vec![Value::number(*value)]), 1)]), Context::default()).unwrap();
            assert_reads(&mut e);
        }
        for (i, value) in values.iter().enumerate().rev() {
            e.update(changes("a", vec![(Row::new(i as u64, vec![Value::number(*value)]), -1)]), Context::default()).unwrap();
            assert_reads(&mut e);
        }
    }

    #[test]
    fn generated_join_and_group_changes_compose(a in prop::collection::vec(0i64..4, 0..8), b in prop::collection::vec(0i64..4, 0..8)) {
        let g = graph(vec![scan("a", 1), scan("b", 1),
            Operator::Join { left: NodeId(0), right: NodeId(1), predicate: f("equal", 2, FunctionOutput::Predicate) },
            Operator::Aggregate { input: NodeId(2), keys: f("first", 2, FunctionOutput::Tuple(1)), reductions: vec![Reduction { function: AggregateIr::Count, argument: None }, Reduction { function: AggregateIr::Sum, argument: Some(f("second", 2, FunctionOutput::Number)) }] },
        ]);
        let mut e = Incremental::new(derive(&g).unwrap(), funcs()).unwrap();
        let rows_a: Vec<_> = a.iter().enumerate().map(|(i, v)| (Row::new(i as u64, vec![Value::number(*v)]), 1)).collect();
        let rows_b: Vec<_> = b.iter().enumerate().map(|(i, v)| (Row::new(i as u64, vec![Value::number(*v)]), 1)).collect();
        let mut delta = changes("a", rows_a.clone()); delta.extend(changes("b", rows_b.clone()));
        e.update(delta, Context::default()).unwrap(); assert_reads(&mut e);
        for i in 0..rows_a.len().max(rows_b.len()) {
            let mut delta = Sources::new();
            if let Some((r, _)) = rows_a.get(i) { delta.extend(changes("a", vec![(r.clone(), -1)])); }
            if let Some((r, _)) = rows_b.get(i) { delta.extend(changes("b", vec![(r.clone(), -1)])); }
            e.update(delta, Context::default()).unwrap(); assert_reads(&mut e);
        }
    }
}
