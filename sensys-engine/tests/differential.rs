//! Differential testing: the Rust kernel and the verified Lean kernel must return
//! identical decisions and certificates for every bundle and trace.
#![cfg(feature = "lean-kernel")]

use sensys_engine::{
    AgentRegistryIr, CompiledSenSysBundleIr, CountCompareIr, CountCompareOp, DecideMode,
    EffectAction, EffectIr, KernelDecision, LeanKernel, SenSysKernel, OperandIr, PolicyBundleIr,
    PolicyRuleIr, PredicateIr, PredicateOp, Quantifier, RequirementIr, RuntimeContext,
    RuntimeDecision, RuntimeDefaultsIr, RustKernel, ScopeIr, ToolCallIr, ToolCallMetadata,
    ToolCallStatus, ToolPatternIr, ToolRegistryIr, TriggerIr, TriggerStatus,
};
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const TOOLS: [&str; 3] = ["alpha", "beta", "gamma"];
const AGENTS: [&str; 2] = ["agent_a", "agent_b"];

fn number() -> impl Strategy<Value = Value> {
    prop_oneof![
        (-3i64..12).prop_map(Value::from),
        // Quarter steps are exact in f64 and print exactly, so both kernels see
        // the same decimal.
        (-12i64..48).prop_map(|q| json!(q as f64 / 4.0)),
        Just(json!(9007199254740993u64)),
        Just(json!(9007199254740992u64)),
        // Equal values with different encodings, so join keys must normalize.
        prop_oneof![
            Just(json!(2)),
            Just(json!(2.0)),
            Just(json!(0)),
            Just(json!(-0.0))
        ],
    ]
}

fn value() -> impl Strategy<Value = Value> {
    prop_oneof![
        number(),
        prop_oneof![Just("x"), Just("y")].prop_map(Value::from),
        any::<bool>().prop_map(Value::from),
        Just(Value::Null),
        prop::collection::vec(number(), 0..3).prop_map(Value::from),
    ]
}

fn candidate_path() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("candidate.args.x"),
        Just("candidate.args.list.0"),
        Just("candidate.args.list.+0"),
        Just("candidate.result.nested.k"),
        Just("candidate.result.missing"),
        Just("candidate.metadata.agent_id"),
        Just("candidate.metadata.team"),
        Just("candidate.step"),
        Just("candidate.status"),
        Just("candidate.error.code"),
        Just("event.args.x"),
        Just("event.step"),
        Just("env.limit"),
        Just("env.deep.list.1"),
    ]
    .prop_map(String::from)
}

fn event_path() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("event.args.x"),
        Just("event.args.list.0"),
        Just("event.tool"),
        Just("event.metadata.agent_id"),
        Just("event.step"),
        Just("env.limit"),
        Just("candidate.args.x"),
    ]
    .prop_map(String::from)
}

fn op() -> impl Strategy<Value = PredicateOp> {
    prop_oneof![
        Just(PredicateOp::Eq),
        Just(PredicateOp::Neq),
        Just(PredicateOp::Gt),
        Just(PredicateOp::Gte),
        Just(PredicateOp::Lt),
        Just(PredicateOp::Lte),
        Just(PredicateOp::In),
        Just(PredicateOp::NotIn),
        Just(PredicateOp::Exists),
        Just(PredicateOp::NotExists),
    ]
}

fn predicate(path: BoxedStrategy<String>) -> impl Strategy<Value = PredicateIr> {
    let right = prop_oneof![
        value().prop_map(OperandIr::constant),
        path.clone().prop_map(OperandIr::path),
    ];
    (path, op(), right).prop_map(|(left, op, right)| PredicateIr {
        left: OperandIr::path(left),
        op,
        right: match op {
            PredicateOp::Exists | PredicateOp::NotExists => None,
            _ => Some(right),
        },
    })
}

fn scope() -> impl Strategy<Value = ScopeIr> {
    prop_oneof![
        Just(ScopeIr::Before {
            anchor: "event.step".into()
        }),
        (1u64..5).prop_map(|window| ScopeIr::WithinSteps {
            window,
            anchor: "event.step".into()
        }),
        prop_oneof![Just("1500ms"), Just("2s"), Just("1m"), Just("5s")].prop_map(|window| {
            ScopeIr::WithinTime {
                window: window.into(),
                anchor: "event.metadata.timestamp".into(),
            }
        }),
    ]
}

fn count_op() -> impl Strategy<Value = CountCompareOp> {
    prop_oneof![
        Just(CountCompareOp::Eq),
        Just(CountCompareOp::Neq),
        Just(CountCompareOp::Gt),
        Just(CountCompareOp::Gte),
        Just(CountCompareOp::Lt),
        Just(CountCompareOp::Lte),
    ]
}

fn requirement(index: usize) -> impl Strategy<Value = RequirementIr> {
    let quantifier = prop_oneof![
        Just(Quantifier::Exists),
        Just(Quantifier::None),
        Just(Quantifier::Forall),
        Just(Quantifier::Count),
    ];
    let compare = prop::option::weighted(
        0.9,
        (
            count_op(),
            prop_oneof![
                (0i64..4).prop_map(|n| OperandIr::constant(json!(n))),
                Just(OperandIr::constant(json!(-1))),
                Just(OperandIr::constant(json!(1.5))),
                Just(OperandIr::path("env.limit")),
            ],
        )
            .prop_map(|(op, right)| CountCompareIr { op, right }),
    );
    let agents = prop::option::of(prop::sample::subsequence(AGENTS.to_vec(), 1..=2));
    (
        quantifier,
        scope(),
        agents,
        prop::sample::select(TOOLS.to_vec()),
        prop_oneof![
            Just(ToolCallStatus::Completed),
            Just(ToolCallStatus::Failed)
        ],
        prop::collection::vec(predicate(candidate_path().boxed()), 0..3),
        compare,
    )
        .prop_map(
            move |(quantifier, scope, agents, tool, status, where_, compare)| RequirementIr {
                requirement_id: format!("req_{index}"),
                quantifier,
                scope,
                agent_ids: agents.map(|agents| agents.into_iter().map(String::from).collect()),
                pattern: ToolPatternIr {
                    tool: tool.into(),
                    status,
                },
                where_,
                compare: if quantifier == Quantifier::Count {
                    compare
                } else {
                    None
                },
            },
        )
}

fn effect() -> impl Strategy<Value = EffectAction> {
    prop_oneof![
        Just(EffectAction::Allow),
        Just(EffectAction::Warn),
        Just(EffectAction::RequireHumanApproval),
        Just(EffectAction::Block),
    ]
}

fn runtime_decision() -> impl Strategy<Value = RuntimeDecision> {
    prop_oneof![
        Just(RuntimeDecision::Allow),
        Just(RuntimeDecision::Warn),
        Just(RuntimeDecision::Block),
    ]
}

fn policy(index: usize) -> impl Strategy<Value = PolicyRuleIr> {
    (
        prop::sample::select(TOOLS.to_vec()),
        prop::collection::vec(predicate(event_path().boxed()), 0..2),
        (0..3usize).prop_flat_map(|n| (0..n).map(requirement).collect::<Vec<_>>()),
        effect(),
        effect(),
    )
        .prop_map(
            move |(tool, where_, requirements, on_pass, on_fail)| PolicyRuleIr {
                policy_id: format!("policy_{index}"),
                description: String::new(),
                trigger: TriggerIr {
                    tool: tool.into(),
                    status: TriggerStatus::Proposed,
                    where_,
                },
                requirements,
                effect: EffectIr { on_pass, on_fail },
            },
        )
}

fn bundle() -> impl Strategy<Value = CompiledSenSysBundleIr> {
    (
        (0..4usize).prop_flat_map(|n| (0..n).map(policy).collect::<Vec<_>>()),
        runtime_decision(),
        runtime_decision(),
    )
        .prop_map(
            |(policies, unmatched_tool, malformed_event)| CompiledSenSysBundleIr {
                tool_registry: ToolRegistryIr { tools: vec![] },
                env_schema: None,
                agent_registry: AgentRegistryIr { agent_ids: vec![] },
                runtime_defaults: RuntimeDefaultsIr {
                    unmatched_tool,
                    malformed_event,
                },
                policy_bundle: PolicyBundleIr {
                    policy_bundle_id: "bundle".into(),
                    version: "0.1.0".into(),
                    environment_id: "env".into(),
                    policies,
                },
            },
        )
}

#[derive(Debug, Clone)]
struct EventSeed {
    step_gap: u64,
    millis_gap: i64,
    tool: &'static str,
    status: ToolCallStatus,
    agent: &'static str,
    x: Value,
    list: Value,
    nested: Value,
    team: Option<Value>,
    error_code: Option<Value>,
}

fn event_seed(status: BoxedStrategy<ToolCallStatus>) -> impl Strategy<Value = EventSeed> {
    (
        (1u64..3, 0i64..2500),
        prop::sample::select(TOOLS.to_vec()),
        status,
        prop::sample::select(AGENTS.to_vec()),
        (value(), prop::collection::vec(number(), 0..2), value()),
        (prop::option::of(value()), prop::option::of(number())),
    )
        .prop_map(
            |(
                (step_gap, millis_gap),
                tool,
                status,
                agent,
                (x, list, nested),
                (team, error_code),
            )| {
                EventSeed {
                    step_gap,
                    millis_gap,
                    tool,
                    status,
                    agent,
                    x,
                    list: Value::from(list),
                    nested,
                    team,
                    error_code,
                }
            },
        )
}

fn build_event(seed: &EventSeed, index: usize, step: u64, millis: i64) -> ToolCallIr {
    let mut extra = BTreeMap::new();
    if let Some(team) = &seed.team {
        extra.insert("team".to_string(), team.clone());
    }
    let seconds = millis.div_euclid(1000);
    let fraction = millis.rem_euclid(1000);
    ToolCallIr {
        tool_call_id: format!("call_{index}"),
        step,
        tool: seed.tool.into(),
        status: seed.status,
        args: json!({ "x": seed.x, "list": seed.list }),
        result: match seed.status {
            ToolCallStatus::Completed => Some(json!({ "nested": { "k": seed.nested } })),
            _ => None,
        },
        error: seed.error_code.as_ref().map(|code| json!({ "code": code })),
        metadata: ToolCallMetadata {
            agent_id: seed.agent.into(),
            run_id: "run".into(),
            timestamp: format!(
                "2026-09-26T10:{:02}:{:02}.{fraction:03}Z",
                seconds / 60,
                seconds % 60
            ),
            extra,
        },
    }
}

fn env() -> impl Strategy<Value = Value> {
    (number(), prop::collection::vec(number(), 0..3))
        .prop_map(|(limit, list)| json!({ "limit": limit, "deep": { "list": list } }))
}

/// Fast and Full must agree on every outcome; a fast witness is always one of
/// the full candidates.
fn assert_fast_matches_full(
    fast: &KernelDecision,
    full: &KernelDecision,
) -> Result<(), TestCaseError> {
    prop_assert_eq!(fast.decision, full.decision);
    prop_assert_eq!(&fast.policy_results, &full.policy_results);
    let fast_policies = &fast.certificate.triggered_policies;
    let full_policies = &full.certificate.triggered_policies;
    prop_assert_eq!(fast_policies.len(), full_policies.len());
    for (fast, full) in fast_policies.iter().zip(full_policies) {
        for (fast, full) in fast.requirements.iter().zip(&full.requirements) {
            prop_assert_eq!(
                fast.passed,
                full.passed,
                "requirement {}",
                &fast.requirement_id
            );
            for witness in &fast.witness_event_ids {
                prop_assert!(full.candidate_event_ids.contains(witness));
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn rust_and_lean_kernels_agree(
        bundle in bundle(),
        env in env(),
        trace in prop::collection::vec(
            event_seed(prop_oneof![Just(ToolCallStatus::Completed), Just(ToolCallStatus::Failed)].boxed()),
            0..30,
        ),
        proposed in prop::collection::vec(event_seed(Just(ToolCallStatus::Proposed).boxed()), 1..3),
    ) {
        let context = RuntimeContext { env };
        let mut rust = RustKernel::new_with_context(&bundle, context.clone()).unwrap();
        let mut lean = LeanKernel::new_with_context(&bundle, context).unwrap();

        let (mut step, mut millis) = (0u64, 0i64);
        for (index, seed) in trace.iter().enumerate() {
            step += seed.step_gap;
            millis += seed.millis_gap;
            let event = build_event(seed, index, step, millis);
            rust.append_event(&event).unwrap();
            lean.append_event(&event).unwrap();
        }
        prop_assert_eq!(rust.tree_head(), lean.tree_head());

        let snapshot = rust.export_snapshot().unwrap();
        let mut restored_lean = LeanKernel::import_snapshot(&snapshot).unwrap();
        let mut restored_rust = RustKernel::import_snapshot(&snapshot).unwrap();
        prop_assert_eq!(restored_rust.tree_head(), rust.tree_head());

        for (offset, seed) in proposed.iter().enumerate() {
            let event = build_event(
                seed,
                100 + offset,
                step + seed.step_gap,
                millis + seed.millis_gap,
            );
            // Lean evaluates the full, never-evicted trace: the reference.
            let reference = lean.decide(&event).unwrap();
            let full = rust.decide_with(&event, DecideMode::Full).unwrap();
            let fast = rust.decide(&event).unwrap();
            prop_assert_eq!(&full, &reference);
            assert_fast_matches_full(&fast, &full)?;

            // Kernels rebuilt from the projected snapshot decide the same way.
            prop_assert_eq!(&restored_lean.decide(&event).unwrap(), &reference);
            prop_assert_eq!(&restored_rust.decide_with(&event, DecideMode::Full).unwrap(), &full);
        }
    }
}
