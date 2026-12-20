//! The modularity proof: a new output kind, aggregate and function, all
//! defined in this file only, validate and evaluate with no change to the
//! IR, the validator or the evaluator.

use crate::core_ir::ext::{AggregateFn, CombineProps, OutputKind, ScalarFn};
use crate::core_ir::ir::*;
use crate::core_ir::validate::{used_extensions, validate_schema};
use crate::core_ir::{error, evaluate, CoreEvent, CoreInput, Registry};
use crate::core_ir::value::{EvalResult, Outcome, Value};
use crate::core_ir::ir::{BinaryOpIr, ExactNumberIr, FieldSchemaIr, LiteralIr, TypeIr};
use std::collections::BTreeMap;

/// `reward`: the exact sum of emitted numbers.
struct Reward;
impl OutputKind for Reward {
    fn name(&self) -> &'static str {
        "reward"
    }
    fn value_type(&self) -> TypeIr {
        TypeIr::Number
    }
    fn validate(&self, value: &Value) -> Result<(), String> {
        matches!(value, Value::Number(_))
            .then_some(())
            .ok_or("a reward is a number".into())
    }
    fn combine(&self, emitted: &[Value], default: &Value) -> Value {
        emitted.iter().fold(default.clone(), |total, v| {
            crate::core_ir::value::binary(BinaryOpIr::Add, total.clone(), v.clone())
                .unwrap_or(total)
        })
    }
    fn props(&self) -> CombineProps {
        CombineProps {
            commutative: true,
            associative: true,
            idempotent: false,
        }
    }
}

/// `distinct_count`: how many different values the group has.
struct DistinctCount;
impl AggregateFn for DistinctCount {
    fn name(&self) -> &'static str {
        "distinct_count"
    }
    fn eval(&self, values: Option<Vec<Value>>, _: usize) -> EvalResult<Value> {
        let values = values.ok_or_else(|| error("distinct_count needs an argument"))?;
        let distinct: std::collections::BTreeSet<_> = values.into_iter().collect();
        Ok(Value::number(distinct.len()))
    }
}

/// `len(s)`: the length of a string.
struct Len;
impl ScalarFn for Len {
    fn name(&self) -> &'static str {
        "len"
    }
    fn arity(&self) -> std::ops::RangeInclusive<usize> {
        1..=1
    }
    fn eval(&self, args: Vec<Value>) -> EvalResult<Value> {
        match &args[0] {
            Value::String(s) => Ok(Value::number(s.chars().count())),
            other => other.required().and(Err(error("len needs a string"))),
        }
    }
}

fn registry() -> Registry {
    Registry::builtin()
        .with_output(Reward)
        .with_aggregate(DistinctCount)
        .with_function(Len)
}

fn num(n: i64) -> LiteralIr {
    LiteralIr::Number(ExactNumberIr {
        numerator: n.to_string(),
        denominator: "1".into(),
    })
}

fn lit(value: LiteralIr) -> CoreExpr {
    CoreExpr::Literal { value }
}

fn path(root: PathRoot, segments: &[&str]) -> CoreExpr {
    CoreExpr::Path {
        root,
        segments: segments.iter().map(|s| s.to_string()).collect(),
    }
}

fn binary(op: BinaryOpIr, left: CoreExpr, right: CoreExpr) -> CoreExpr {
    CoreExpr::Binary {
        op,
        left: Box::new(left),
        right: Box::new(right),
    }
}

fn field(name: &str, ty: TypeIr) -> FieldSchemaIr {
    FieldSchemaIr {
        name: name.into(),
        ty,
        optional: false,
        default: None,
    }
}

/// An RL-style program: `message` events (a new kind, declared as data),
/// rewarded when short and from few distinct senders.
pub(super) fn program(registry: &Registry) -> CoreProgram {
    let node = |id, op| Node { id: NodeId(id), op };
    let rule = Rule {
        id: "short_answers".into(),
        description: "reward short answers from few senders".into(),
        trigger: Trigger {
            kind: "message".into(),
            matching: vec![FieldMatch {
                path: vec!["role".into()],
                value: LiteralIr::String("assistant".into()),
            }],
            filters: vec![],
        },
        lets: vec![Let {
            name: "senders".into(),
            root: NodeId(3),
            result_type: TypeIr::Number,
        }],
        nodes: vec![
            node(
                0,
                Op::Scan {
                    kind: "message".into(),
                    alias: "m".into(),
                    matching: vec![],
                    window: Some(Window::WithinSteps { steps: 10 }),
                },
            ),
            node(
                1,
                Op::Aggregate {
                    input: NodeId(0),
                    keys: vec![],
                    aggregates: vec![AggregateCall {
                        slot: 0,
                        function: "distinct_count".into(),
                        argument: Some(path(PathRoot::Alias("m".into()), &["sender"])),
                    }],
                },
            ),
            node(
                2,
                Op::Project {
                    input: NodeId(1),
                    expr: CoreExpr::AggregateValue { slot: 0 },
                },
            ),
            node(
                3,
                Op::Materialize {
                    input: NodeId(2),
                    mode: Cardinality::Scalar,
                },
            ),
        ],
        check: vec![
            binary(
                BinaryOpIr::Lte,
                CoreExpr::Call {
                    function: "len".into(),
                    args: vec![path(PathRoot::Event, &["text"])],
                },
                lit(num(5)),
            ),
            binary(
                BinaryOpIr::Lte,
                path(PathRoot::Let("senders".into()), &[]),
                lit(num(2)),
            ),
        ],
        case: Case {
            pass: num(1),
            fail: num(-1),
            missing: num(0),
            error: num(0),
        },
        emit: "score".into(),
        origins: None,
    };
    let mut program = CoreProgram {
        version: CORE_IR_VERSION,
        id: "rl".into(),
        label: "1".into(),
        environment_id: "sim".into(),
        event_kinds: vec![EventKindDecl {
            name: "message".into(),
            fields: vec![
                field("role", TypeIr::String),
                field("sender", TypeIr::String),
                field("text", TypeIr::String),
            ],
            key: None,
            variants: vec![],
        }],
        environment: vec![],
        agents: vec![],
        outputs: vec![OutputDecl {
            name: "score".into(),
            kind: "reward".into(),
            default: num(0),
            defaults: Default::default(),
        }],
        rules: vec![rule],
        runtime: RuntimeSettings::default(),
        requires: vec![],
        judgments: vec![],
    };
    program.requires = used_extensions(&program, registry);
    program
}

fn message(step: u64, role: &str, sender: &str, text: &str) -> CoreEvent {
    CoreEvent {
        kind: "message".into(),
        step,
        time: (step * 1000).into(),
        id: format!("m{step}"),
        value: Value::record([
            ("role", Value::String(role.into())),
            ("sender", Value::String(sender.into())),
            ("text", Value::String(text.into())),
        ]),
    }
}

#[test]
fn new_extensions_need_no_core_changes() {
    let registry = registry();
    let program = program(&registry);
    validate_schema(&program, &registry).unwrap();
    assert_eq!(
        program
            .requires
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["reward", "distinct_count", "len"]
    );

    let decide = |text: &str, senders: &[&str]| {
        let history = senders
            .iter()
            .enumerate()
            .map(|(i, s)| message(i as u64 + 1, "user", s, "hi"))
            .collect();
        let input = CoreInput {
            event: message(senders.len() as u64 + 1, "assistant", "bot", text),
            history,
            environment: Value::Record(BTreeMap::new()),
        };
        evaluate(&program, &registry, &input)
    };

    let pass = decide("ok", &["a", "b", "a"]);
    assert_eq!(pass.rules[0].outcome, Outcome::Pass);
    assert_eq!(pass.outputs["score"], Value::number(1));

    let long = decide("far too long", &["a"]);
    assert_eq!(long.rules[0].outcome, Outcome::Fail);
    assert_eq!(long.outputs["score"], Value::number(-1));

    let crowded = decide("ok", &["a", "b", "c"]);
    assert_eq!(crowded.rules[0].outcome, Outcome::Fail);

    // A user message does not match the trigger: nothing is emitted.
    let mut input = CoreInput {
        event: message(1, "user", "a", "ok"),
        history: vec![],
        environment: Value::Record(BTreeMap::new()),
    };
    let skipped = evaluate(&program, &registry, &input);
    assert_eq!(skipped.rules[0].outcome, Outcome::NotApplicable);
    assert_eq!(skipped.outputs["score"], Value::number(0));

    // `len` of a number is an ERROR, which emits the error case.
    input.event = message(1, "assistant", "a", "ok");
    input.event.value = Value::record([
        ("role", Value::String("assistant".into())),
        ("text", Value::number(3)),
    ]);
    let faulted = evaluate(&program, &registry, &input);
    assert_eq!(faulted.rules[0].outcome, Outcome::Error);
}

#[test]
fn without_the_extension_registered_the_program_is_rejected() {
    let program = program(&registry());
    let errors = validate_schema(&program, &Registry::builtin()).unwrap_err();
    let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
    for expected in [
        "requires unknown output kind `reward`",
        "requires unknown aggregate `distinct_count`",
        "requires unknown function `len`",
        "unknown output kind `reward`",
    ] {
        assert!(
            messages.iter().any(|m| m.contains(expected)),
            "{expected} not in {messages:#?}"
        );
    }
}

#[test]
fn a_bad_pattern_is_a_compile_error() {
    let registry = registry();
    let matches = |pattern: &str| CoreExpr::Call {
        function: "matches".into(),
        args: vec![path(PathRoot::Event, &["text"]), lit(LiteralIr::String(pattern.into()))],
    };
    let mut program = program(&registry);
    program.rules[0].check.push(matches("^ok$"));
    program.requires.push(registry.reference(ExtKind::Function, "matches").unwrap());
    validate_schema(&program, &registry).unwrap();

    program.rules[0].check.push(matches("(unclosed"));
    let errors = validate_schema(&program, &registry).unwrap_err();
    assert!(
        errors.iter().any(|e| e.to_string().contains("bad pattern `(unclosed`")),
        "{errors:#?}"
    );
}

#[test]
fn registry_describes_itself_for_front_ends() {
    let description = registry().describe();
    let names = |key: &str| -> Vec<String> {
        description[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(names("outputs"), ["decision", "reward"]);
    assert_eq!(
        names("aggregates"),
        ["count", "distinct_count", "max", "min", "sum"]
    );
    assert_eq!(names("functions"), ["len", "matches", "text"]);
    assert_eq!(description["functions"][0]["max_args"], 1);
}

#[test]
fn the_checker_reads_extension_programs() {
    let registry = registry();
    let mut program = program(&registry);
    // A copy that can never apply: `text` is never both "a" and "b".
    let mut dead = program.rules[0].clone();
    dead.id = "dead".into();
    let text = |s: &str| {
        binary(
            BinaryOpIr::Eq,
            path(PathRoot::Event, &["text"]),
            lit(LiteralIr::String(s.into())),
        )
    };
    dead.trigger.filters = vec![binary(BinaryOpIr::And, text("a"), text("b"))];
    program.rules.push(dead);
    let report = crate::check::check_core(&program, &registry);
    // `len(...)` and the let are opaque, so the original rule is quiet;
    // `reward` has no severity, so nothing is reported as covered.
    let found: Vec<_> = report
        .findings
        .iter()
        .map(|f| (f.kind.label(), f.policies.clone()))
        .collect();
    assert_eq!(found, vec![("dead-policy", vec!["dead".to_string()])]);
}
