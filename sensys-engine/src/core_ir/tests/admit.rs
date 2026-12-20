//! Value-level admission (`eval::admit`), for events that did not come
//! through the JSON codec.

use crate::core_ir::eval::admit::{conforms, Malformed, Tip};
use crate::core_ir::tools::{tool_event, ToolStatus};
use crate::core_ir::{decide, CoreInput, Registry};
use crate::frontend::LoweringContext;
use crate::optimizer::reference::Value;
use std::collections::BTreeMap;

fn program() -> crate::core_ir::CoreProgram {
    let source = "SENSYS 1
TOOL pay { ARGS { amount: number note: string? tags: array<string> } RESULT { ok: boolean } }
POLICY p { WHEN pay.PROPOSED REQUIRE event.args.amount > 0 ON PASS ALLOW ON FAIL BLOCK }";
    let ctx = LoweringContext {
        policy_bundle_id: "admit".into(),
        version: "1".into(),
        environment_id: "test".into(),
    };
    crate::frontend::compile_sensys_core_diagnostics(source, ctx).unwrap()
}

fn pay(status: ToolStatus, step: u64, args: Value) -> crate::core_ir::CoreEvent {
    let mut payload = BTreeMap::from([("args".to_string(), args)]);
    if status == ToolStatus::Completed {
        payload.insert("result".into(), Value::record([("ok", Value::Boolean(true))]));
    }
    tool_event("pay", status, step, &step.into(), &format!("c{step}"), &payload)
}

fn args(amount: Value) -> Value {
    Value::record([("amount", amount), ("tags", Value::Array(vec![]))])
}

fn messages(reasons: &[Malformed]) -> Vec<String> {
    reasons.iter().map(|r| r.to_string()).collect()
}

#[test]
fn values_are_checked_against_the_schema() {
    let program = program();
    let check = |args: Value| messages(&conforms(&program, &pay(ToolStatus::Proposed, 1, args)));
    assert!(check(args(Value::number(5))).is_empty());
    assert_eq!(check(args(Value::String("5".into()))), ["`args.amount` must be a number"]);
    assert_eq!(check(Value::record([("amount", Value::number(1))])), ["missing `args.tags`"]);
    assert_eq!(
        check(Value::record([
            ("amount", Value::number(1)),
            ("tags", Value::Array(vec![Value::String("a".into()), Value::Null])),
            ("note", Value::Null),
            ("extra", Value::Null),
        ])),
        ["`args.extra` is not declared", "`args.tags[1]` must be a string"]
    );
    // A completed call needs its result; a proposal must not carry one.
    let mut event = pay(ToolStatus::Completed, 1, args(Value::number(1)));
    assert!(conforms(&program, &event).is_empty());
    event.kind = ToolStatus::Proposed.kind().into();
    assert_eq!(messages(&conforms(&program, &event)), ["`result` is not declared"]);
    event.kind = "tool_retried".into();
    assert_eq!(conforms(&program, &event), [Malformed::UnknownKind { kind: "tool_retried".into() }]);
}

#[test]
fn a_refused_event_leaves_the_tip_unchanged() {
    let program = program();
    let mut tip = Tip::default();
    tip.admit(&program, &pay(ToolStatus::Completed, 4, args(Value::number(1)))).unwrap();
    let before = tip.clone();
    let reasons = tip
        .admit(&program, &pay(ToolStatus::Completed, 4, args(Value::Null)))
        .unwrap_err();
    assert_eq!(reasons.len(), 3, "{reasons:?}"); // schema, step and id
    assert_eq!(tip, before);
}

#[test]
fn decide_runs_rules_only_for_admitted_events() {
    let program = program();
    let registry = Registry::builtin();
    let input = |event, history| CoreInput { event, history, environment: Value::record([]) };
    let good = decide(
        &program,
        &registry,
        &input(
            pay(ToolStatus::Proposed, 2, args(Value::number(3))),
            vec![pay(ToolStatus::Completed, 1, args(Value::number(1)))],
        ),
    )
    .unwrap();
    assert!(good.malformed.is_empty());
    assert_eq!(good.outputs["decision"], Value::String("allow".into()));

    // Without admission this event would pass to ALLOW.
    let stale = decide(
        &program,
        &registry,
        &input(
            pay(ToolStatus::Proposed, 1, args(Value::number(3))),
            vec![pay(ToolStatus::Completed, 1, args(Value::number(1)))],
        ),
    )
    .unwrap();
    assert_eq!(
        stale.malformed,
        [
            Malformed::StepNotIncreasing { last: 1, step: 1 },
            Malformed::DuplicateId { id: "c1".into() }
        ]
    );
    assert_eq!(stale.outputs["decision"], Value::String("block".into()));
    assert!(stale.rules[0].let_values.is_empty());

    let rejected = decide(
        &program,
        &registry,
        &input(
            pay(ToolStatus::Proposed, 9, args(Value::number(3))),
            vec![
                pay(ToolStatus::Completed, 1, args(Value::number(1))),
                pay(ToolStatus::Completed, 2, args(Value::Boolean(true))),
            ],
        ),
    )
    .unwrap_err();
    assert_eq!(rejected.index, 1);
}
