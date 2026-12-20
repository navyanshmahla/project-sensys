//! Each structural rule of `validate`, by breaking a valid program.

use super::ext::program;
use crate::core_ir::ir::*;
use crate::core_ir::validate::{validate, validate_schema};
use crate::core_ir::Registry;
use crate::core_ir::ir::{LiteralIr, TypeIr};

fn registry() -> Registry {
    use crate::core_ir::ext::{AggregateFn, OutputKind, ScalarFn};
    use crate::optimizer::reference::{EvalResult, Value};
    // Stand-ins with the names the sample program uses.
    struct Reward;
    impl OutputKind for Reward {
        fn name(&self) -> &'static str {
            "reward"
        }
        fn value_type(&self) -> TypeIr {
            TypeIr::Number
        }
        fn validate(&self, v: &Value) -> Result<(), String> {
            matches!(v, Value::Number(_))
                .then_some(())
                .ok_or("a reward is a number".into())
        }
        fn combine(&self, _: &[Value], default: &Value) -> Value {
            default.clone()
        }
    }
    struct Distinct;
    impl AggregateFn for Distinct {
        fn name(&self) -> &'static str {
            "distinct_count"
        }
        fn eval(&self, _: Option<Vec<Value>>, rows: usize) -> EvalResult<Value> {
            Ok(Value::number(rows))
        }
    }
    struct Len;
    impl ScalarFn for Len {
        fn name(&self) -> &'static str {
            "len"
        }
        fn arity(&self) -> std::ops::RangeInclusive<usize> {
            1..=1
        }
        fn eval(&self, _: Vec<Value>) -> EvalResult<Value> {
            Ok(Value::number(0))
        }
    }
    Registry::builtin()
        .with_output(Reward)
        .with_aggregate(Distinct)
        .with_function(Len)
}

/// Break a copy of the sample program and expect `message` among the errors.
fn rejects(message: &str, schema: bool, break_it: impl FnOnce(&mut CoreProgram)) {
    let registry = registry();
    let mut program = program(&registry);
    validate_schema(&program, &registry).expect("the sample is valid");
    break_it(&mut program);
    let result = if schema {
        validate_schema(&program, &registry)
    } else {
        validate(&program, &registry)
    };
    let errors: Vec<String> = result
        .unwrap_err()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        errors.iter().any(|e| e.contains(message)),
        "`{message}` not in {errors:#?}"
    );
}

fn rule(p: &mut CoreProgram) -> &mut Rule {
    &mut p.rules[0]
}

fn node(p: &mut CoreProgram, id: u32) -> &mut Op {
    &mut p.rules[0]
        .nodes
        .iter_mut()
        .find(|n| n.id == NodeId(id))
        .unwrap()
        .op
}

#[test]
fn program_level_errors() {
    rejects("core IR version 9", false, |p| p.version = 9);
    rejects("event kind `message` declared twice", false, |p| {
        let kind = p.event_kinds[0].clone();
        p.event_kinds.push(kind);
    });
    rejects("has variants but no key", false, |p| {
        p.event_kinds[0].variants.push(EventVariant {
            key: "a".into(),
            fields: vec![],
            origin: None,
        })
    });
    rejects("output `score` declared twice", false, |p| {
        let output = p.outputs[0].clone();
        p.outputs.push(output);
    });
    rejects(
        "default of output `score`: a reward is a number",
        false,
        |p| p.outputs[0].default = LiteralIr::String("high".into()),
    );
    rejects("malformed value for unknown output `nope`", false, |p| {
        p.runtime.malformed.insert("nope".into(), LiteralIr::Null);
    });
    rejects("rule declared twice", false, |p| {
        let rule = p.rules[0].clone();
        p.rules.push(rule);
    });
}

#[test]
fn extension_errors() {
    rejects("`len` is used but not listed in requires", false, |p| {
        p.requires.retain(|r| r.name != "len")
    });
    rejects("version 7, but version 1 is registered", false, |p| {
        p.requires[0].version = 7
    });
    rejects("requires lists `len` twice", false, |p| {
        let r = p.requires.last().unwrap().clone();
        p.requires.push(r);
    });
    rejects("unknown function `nope`", false, |p| {
        rule(p).check[0] = CoreExpr::Call {
            function: "nope".into(),
            args: vec![],
        }
    });
    rejects("`len` takes 1..=1 arguments, got 0", false, |p| {
        rule(p).check[0] = CoreExpr::Call {
            function: "len".into(),
            args: vec![],
        }
    });
}

#[test]
fn rule_errors() {
    rejects("emits to unknown output `nope`", false, |p| {
        rule(p).emit = "nope".into()
    });
    rejects(
        "case fail of output `score`: a reward is a number",
        false,
        |p| rule(p).case.fail = LiteralIr::Boolean(false),
    );
    rejects("trigger uses unknown event kind `nope`", false, |p| {
        rule(p).trigger.kind = "nope".into()
    });
    rejects("let `senders` declared twice", false, |p| {
        let l = rule(p).lets[0].clone();
        rule(p).lets.push(l);
    });
    rejects("let `senders` has unknown root node 9", false, |p| {
        rule(p).lets[0].root = NodeId(9)
    });
    rejects("let `senders` root must be a materialize", false, |p| {
        rule(p).lets[0].root = NodeId(2)
    });
    rejects("unknown let `nope`", false, |p| {
        rule(p).check[1] = CoreExpr::Path {
            root: PathRoot::Let("nope".into()),
            segments: vec![],
        }
    });
    rejects("unknown variable `v`", false, |p| {
        rule(p).check[1] = CoreExpr::Path {
            root: PathRoot::Variable("v".into()),
            segments: vec![],
        }
    });
    rejects("unknown alias `m`", false, |p| {
        rule(p).check[1] = CoreExpr::Path {
            root: PathRoot::Alias("m".into()),
            segments: vec![],
        }
    });
}

#[test]
fn query_errors() {
    rejects("node 0 declared twice", false, |p| {
        let n = rule(p).nodes[0].clone();
        rule(p).nodes.push(n);
    });
    rejects("unknown node 9", false, |p| {
        if let Op::Aggregate { input, .. } = node(p, 1) {
            *input = NodeId(9);
        }
    });
    rejects("is part of a cycle", false, |p| {
        *node(p, 0) = Op::Filter {
            input: NodeId(2),
            predicate: CoreExpr::Literal {
                value: LiteralIr::Boolean(true),
            },
        }
    });
    rejects("unknown aggregate slot 4", false, |p| {
        if let Op::Project { expr, .. } = node(p, 2) {
            *expr = CoreExpr::AggregateValue { slot: 4 };
        }
    });
    rejects("aggregate slot 0 used twice", false, |p| {
        if let Op::Aggregate { aggregates, .. } = node(p, 1) {
            let a = aggregates[0].clone();
            aggregates.push(a);
        }
    });
    rejects("need a projection below them", false, |p| {
        if let Op::Materialize { input, .. } = node(p, 3) {
            *input = NodeId(1);
        }
    });
    rejects("let `senders` is read before it is declared", false, |p| {
        *node(p, 0) = Op::LetRef {
            name: "senders".into(),
            alias: "m".into(),
        }
    });
    rejects("sort key needs `x` to be an event alias", false, |p| {
        rule(p).nodes.push(Node {
            id: NodeId(4),
            op: Op::Sort {
                input: NodeId(0),
                keys: vec![SortKey {
                    key: SortKeyKind::EventStep { alias: "x".into() },
                    direction: crate::core_ir::ir::OrderDirectionIr::Asc,
                }],
            },
        })
    });
}

#[test]
fn schema_errors_only_in_the_schema_check() {
    let unknown_field = |p: &mut CoreProgram| {
        rule(p).check[0] = CoreExpr::Path {
            root: PathRoot::Event,
            segments: vec!["txt".into()],
        }
    };
    rejects("unknown field `txt` in `event`", true, unknown_field);
    let registry = registry();
    let mut p = program(&registry);
    unknown_field(&mut p);
    assert!(
        validate(&p, &registry).is_ok(),
        "an unknown field reads as MISSING; it is not structural"
    );
}
