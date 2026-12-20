//! Parity: the core IR evaluator, run on a translated program, agrees with
//! the PolicyIR reference evaluator on every outcome, decision, fault and
//! demanded let value (which also pins laziness).
//!
//! `assert_parity` is called from the existing oracle helpers in the
//! reference, optimizer, incremental and physical test suites, so every
//! program and trace they generate is a parity case.

use crate::core_ir::ext::output::decision;
use crate::core_ir::translate::{translate_input, translate_program, DECISION};
use crate::core_ir::{evaluate, evaluate_let, validate, CoreEvaluation, CoreProgram, Registry};
use crate::optimizer::reference::{evaluate_ir, evaluate_ir_binding, Evaluation, Input, Value};
use crate::policy_ir::CompiledPolicyProgramIr;

pub(crate) fn translated(program: &CompiledPolicyProgramIr, registry: &Registry) -> CoreProgram {
    let core = translate_program(program, registry).expect("PolicyIR translates to core IR");
    if let Err(errors) = validate(&core, registry) {
        let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
        panic!("translated program is invalid:\n{}", errors.join("\n"));
    }
    core
}

pub(crate) fn assert_parity(program: &CompiledPolicyProgramIr, input: &Input) {
    let registry = Registry::builtin();
    let core = translated(program, &registry);
    assert_plans_match(program, &core);
    let old = evaluate_ir(program, input);
    let new = evaluate(&core, &registry, &translate_input(input));
    compare(&old, &new);
}

/// The planners see the same logical plan from the core program as from
/// PolicyIR. The two runtime defaults the core IR folds into each rule's
/// case, and an empty versus absent environment, are normalised.
pub(crate) fn assert_plans_match(program: &CompiledPolicyProgramIr, core: &CoreProgram) {
    let mut expected = crate::logical_plan::planner::build_logical_plan(program).unwrap();
    expected.runtime.missing_value = crate::core_ir::ir::DecisionIr::Block;
    expected.runtime.evaluation_error = crate::core_ir::ir::DecisionIr::Block;
    if expected
        .catalog
        .environment
        .as_ref()
        .is_some_and(|e| e.fields.is_empty())
    {
        expected.catalog.environment = None;
    }
    let actual = crate::core_ir::plan::to_logical(core).expect("core program is plannable");
    assert_eq!(actual, expected, "logical plan from core IR");
}

/// One let forced on its own, as `evaluate_ir_binding` does.
pub(crate) fn assert_let_parity(
    program: &CompiledPolicyProgramIr,
    policy: usize,
    input: &Input,
    name: &str,
) {
    let registry = Registry::builtin();
    let core = translated(program, &registry);
    let old = evaluate_ir_binding(&program.bundle.policies[policy], input, name);
    let new = evaluate_let(
        &core.rules[policy],
        &registry,
        &translate_input(input),
        name,
    );
    assert_eq!(old.value, new.value, "let `{name}` value");
    assert_eq!(
        old.binding_values, new.let_values,
        "let `{name}`: demanded lets"
    );
    assert_eq!(
        old.binding_presence, new.let_presence,
        "let `{name}`: existence checks"
    );
    assert_eq!(
        old.binding_evaluations, new.let_evaluations,
        "let `{name}`: evaluation counts"
    );
}

fn compare(old: &Evaluation, new: &CoreEvaluation) {
    assert_eq!(old.policies.len(), new.rules.len(), "rule count");
    for (o, n) in old.policies.iter().zip(&new.rules) {
        let id = &o.policy_id;
        assert_eq!(o.policy_id, n.rule_id);
        assert_eq!(o.outcome, n.outcome, "rule `{id}`: outcome");
        assert_eq!(o.fault, n.fault, "rule `{id}`: fault");
        let emitted = o.decision.map(|d| Value::String(decision::value(d).into()));
        assert_eq!(emitted, n.emitted, "rule `{id}`: emitted decision");
        assert_eq!(o.binding_values, n.let_values, "rule `{id}`: demanded lets");
        assert_eq!(
            o.binding_presence, n.let_presence,
            "rule `{id}`: existence checks"
        );
        assert_eq!(
            o.binding_evaluations, n.let_evaluations,
            "rule `{id}`: evaluation counts"
        );
    }
    assert_eq!(
        Some(&Value::String(decision::value(old.decision).into())),
        new.outputs.get(DECISION),
        "final decision"
    );
}

// ---- Parity on compiled `.sensys` programs ----

use crate::core_ir::ir::CoreExpr;
use crate::core_ir::validate::validate_schema;
use crate::optimizer::reference::{Event, EventStatus};
use crate::physical_plan::fixtures::{self, BODIES, CHURN_BODIES, FIXTURES};
use crate::core_ir::ir::{LiteralIr, TypeIr};
use crate::{compile_sensys_source, LoweringContext};
use std::collections::BTreeMap;

fn compile(source: &str) -> CompiledPolicyProgramIr {
    let program = compile_sensys_source(
        source,
        LoweringContext {
            policy_bundle_id: "parity".into(),
            version: "1".into(),
            environment_id: "test".into(),
        },
    )
    .unwrap();
    // Programs from the front end also pass the schema check.
    let registry = Registry::builtin();
    if let Err(errors) = validate_schema(&translated(&program, &registry), &registry) {
        let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
        panic!("schema check failed:\n{}", errors.join("\n"));
    }
    program
}

#[test]
fn physical_fixtures_agree_over_generated_traces() {
    let sources = FIXTURES
        .iter()
        .map(|(_, s)| s.to_string())
        .chain(BODIES.iter().map(|b| fixtures::policy(b)))
        .chain(CHURN_BODIES.iter().map(|(_, b)| fixtures::policy(b)));
    for source in sources {
        let program = compile(&source);
        for keys in [1, 3] {
            let mut history = Vec::new();
            for step in 1..=24 {
                for limit in [1, 4, 100] {
                    let input = fixtures::context(
                        &history,
                        step + 1,
                        (step as i64 + 1) * 1_000_000_000,
                        "customer_0",
                        limit,
                    );
                    assert_parity(&program, &input);
                }
                history.push(if keys == 1 {
                    fixtures::generated(step, 2)
                } else {
                    fixtures::generated_skewed(step, keys)
                });
            }
        }
    }
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next() % items.len()]
    }
    fn chance(&mut self, n: usize) -> bool {
        self.next().is_multiple_of(n)
    }
}

/// Constants of the program, so random values hit its comparisons.
fn pool(core: &CoreProgram) -> Vec<Value> {
    let mut pool = vec![
        Value::number(0),
        Value::number(1),
        Value::String("x".into()),
    ];
    for rule in &core.rules {
        for e in rule.exprs() {
            e.walk(&mut |e| {
                if let CoreExpr::Literal { value } = e {
                    if let Ok(v) = crate::optimizer::reference::value::literal(value) {
                        pool.push(v);
                    }
                    if let LiteralIr::Number(_) = value {
                        if let Ok(v) = crate::optimizer::reference::value::literal(value) {
                            for d in [-1, 1] {
                                pool.extend(
                                    crate::optimizer::reference::value::binary(
                                        crate::core_ir::ir::BinaryOpIr::Add,
                                        v.clone(),
                                        Value::number(d),
                                    )
                                    .ok(),
                                );
                            }
                        }
                    }
                }
            });
        }
    }
    for agent in &core.agents {
        pool.push(Value::String(agent.clone()));
    }
    pool
}

fn random(rng: &mut Lcg, ty: &TypeIr, pool: &[Value]) -> Value {
    let typed = |f: fn(&Value) -> bool| pool.iter().filter(|v| f(v)).cloned().collect::<Vec<_>>();
    // Now and then a value of the wrong type, so ERROR paths are exercised too.
    if !matches!(ty, TypeIr::Object { .. } | TypeIr::Optional { .. }) && rng.chance(20) {
        return rng.pick(pool).clone();
    }
    match ty {
        TypeIr::Optional { inner } => {
            if rng.chance(4) {
                Value::Missing
            } else {
                random(rng, inner, pool)
            }
        }
        TypeIr::Object { fields } => Value::Record(
            fields
                .iter()
                .filter_map(|f| {
                    let v = random(rng, &f.ty, pool);
                    (!(f.optional && rng.chance(4)) && v != Value::Missing)
                        .then(|| (f.name.clone(), v))
                })
                .collect(),
        ),
        TypeIr::Array { items } => Value::Array(
            (0..rng.next() % 3)
                .map(|_| random(rng, items, pool))
                .collect(),
        ),
        TypeIr::Number => rng.pick(&typed(|v| matches!(v, Value::Number(_)))).clone(),
        TypeIr::String => rng.pick(&typed(|v| matches!(v, Value::String(_)))).clone(),
        TypeIr::Boolean => Value::Boolean(rng.chance(2)),
        TypeIr::Duration => {
            let d = typed(|v| matches!(v, Value::Duration(_)));
            if d.is_empty() {
                Value::Duration((rng.next() % 5).into())
            } else {
                rng.pick(&d).clone()
            }
        }
        TypeIr::Timestamp => Value::Timestamp((rng.next() % 10).into()),
        TypeIr::Null => Value::Null,
        TypeIr::Any => rng.pick(pool).clone(),
    }
}

fn random_event(
    rng: &mut Lcg,
    program: &CompiledPolicyProgramIr,
    pool: &[Value],
    step: u64,
    status: EventStatus,
) -> Event {
    let tool = rng.pick(&program.tool_registry).clone();
    let mut payload = BTreeMap::from([
        (
            "args".to_string(),
            random(
                rng,
                &TypeIr::Object {
                    fields: tool.args.clone(),
                },
                pool,
            ),
        ),
        (
            "metadata".to_string(),
            Value::record([
                ("agent_id", random(rng, &TypeIr::String, pool)),
                ("run_id", Value::String("run".into())),
            ]),
        ),
    ]);
    match status {
        EventStatus::Completed => {
            payload.insert(
                "result".into(),
                random(
                    rng,
                    &TypeIr::Object {
                        fields: tool.result.clone(),
                    },
                    pool,
                ),
            );
        }
        EventStatus::Failed => {
            payload.insert(
                "error".into(),
                Value::record([("message", Value::String("failed".into()))]),
            );
        }
        EventStatus::Proposed => {}
    }
    Event {
        tool: tool.name,
        status,
        step,
        timestamp: (step as i64 * 1_000_000_000 + (rng.next() % 3) as i64).into(),
        tool_call_id: format!("c{step}"),
        payload,
    }
}

/// Random decisions over a program: random histories, events and environments
/// drawn mostly from the program's own constants.
fn sweep(program: &CompiledPolicyProgramIr, seed: u64, cases: usize) -> BTreeMap<String, usize> {
    let mut seen = BTreeMap::new();
    let registry = Registry::builtin();
    let pool = pool(&translated(program, &registry));
    let env_fields = program
        .environment
        .as_ref()
        .map(|e| e.fields.clone())
        .unwrap_or_default();
    let mut rng = Lcg(seed);
    for _ in 0..cases {
        let len = rng.next() % 10;
        let history: Vec<Event> = (1..=len as u64)
            .map(|step| {
                let status = if rng.chance(3) {
                    EventStatus::Failed
                } else {
                    EventStatus::Completed
                };
                random_event(&mut rng, program, &pool, step, status)
            })
            .collect();
        let event = random_event(
            &mut rng,
            program,
            &pool,
            len as u64 + 1,
            EventStatus::Proposed,
        );
        let environment = random(
            &mut rng,
            &TypeIr::Object {
                fields: env_fields.clone(),
            },
            &pool,
        );
        let input = Input {
            event,
            history,
            environment,
        };
        assert_parity(program, &input);
        for p in evaluate_ir(program, &input).policies {
            *seen.entry(format!("{:?}", p.outcome)).or_default() += 1;
        }
    }
    seen
}

/// The sweep must reach every outcome, or parity on it means little.
fn assert_covers(seen: &BTreeMap<String, usize>, outcomes: &[&str]) {
    for outcome in outcomes {
        assert!(
            seen.get(*outcome).copied().unwrap_or(0) > 0,
            "no {outcome} in {seen:?}"
        );
    }
}

#[test]
fn documented_examples_agree_on_random_decisions() {
    let doc = include_str!("../../../../internal/docs/sensys-examples.mdx");
    let blocks: Vec<&str> = doc
        .split("```sensys")
        .skip(1)
        .map(|b| b.split("```").next().unwrap())
        .collect();
    assert!(blocks.len() > 1);
    let program = compile(&blocks.concat());
    let seen = sweep(&program, 11, 3000);
    assert_covers(
        &seen,
        &["NotApplicable", "Pass", "Fail", "Missing", "Error"],
    );
}

#[test]
fn physical_fixtures_agree_on_random_decisions() {
    let mut seen = BTreeMap::new();
    let sources = FIXTURES
        .iter()
        .map(|(_, s)| s.to_string())
        .chain(BODIES.iter().map(|b| fixtures::policy(b)));
    for (i, source) in sources.enumerate() {
        for (k, v) in sweep(&compile(&source), 100 + i as u64, 500) {
            *seen.entry(k).or_default() += v;
        }
    }
    assert_covers(&seen, &["NotApplicable", "Pass", "Fail", "Error"]);
}
