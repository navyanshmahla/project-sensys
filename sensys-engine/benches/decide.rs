//! Kernel latency and retained-state benchmarks.
//!
//! Each run models an agent: `policies` policies (one per guarded tool), each
//! requiring a prior eligible verification for the same case, and a trace of
//! `trace_len` completed verifications carrying a large result payload.

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use sensys_engine::{
    AgentRegistryIr, CompiledSenSysBundleIr, EffectAction, EffectIr, SenSysKernel, OperandIr,
    PolicyBundleIr, PolicyRuleIr, PredicateIr, PredicateOp, Quantifier, RequirementIr,
    RuntimeDefaultsIr, RustKernel, ScopeIr, ToolCallIr, ToolCallMetadata, ToolCallStatus,
    ToolPatternIr, ToolRegistryIr, TriggerIr, TriggerStatus,
};
use serde_json::json;
use std::collections::BTreeMap;

const CASES: usize = 500;
const PAYLOAD_BYTES: usize = 2_048;

fn bundle(policies: usize, scope: ScopeIr) -> CompiledSenSysBundleIr {
    let policies = (0..policies)
        .map(|index| PolicyRuleIr {
            policy_id: format!("policy_{index}"),
            description: String::new(),
            trigger: TriggerIr {
                tool: format!("act_{index}"),
                status: TriggerStatus::Proposed,
                where_: vec![],
            },
            requirements: vec![RequirementIr {
                requirement_id: format!("req_{index}"),
                quantifier: Quantifier::Exists,
                scope: scope.clone(),
                agent_ids: None,
                pattern: ToolPatternIr {
                    tool: format!("verify_{}", index % 8),
                    status: ToolCallStatus::Completed,
                },
                where_: vec![
                    PredicateIr {
                        left: OperandIr::path("candidate.args.case_id"),
                        op: PredicateOp::Eq,
                        right: Some(OperandIr::path("event.args.case_id")),
                    },
                    PredicateIr {
                        left: OperandIr::path("candidate.result.eligible"),
                        op: PredicateOp::Eq,
                        right: Some(OperandIr::constant(json!(true))),
                    },
                ],
                compare: None,
            }],
            effect: EffectIr {
                on_pass: EffectAction::Allow,
                on_fail: EffectAction::Block,
            },
        })
        .collect();

    CompiledSenSysBundleIr {
        tool_registry: ToolRegistryIr { tools: vec![] },
        env_schema: None,
        agent_registry: AgentRegistryIr { agent_ids: vec![] },
        runtime_defaults: RuntimeDefaultsIr::default(),
        policy_bundle: PolicyBundleIr {
            policy_bundle_id: "bench".into(),
            version: "0.1.0".into(),
            environment_id: "bench".into(),
            policies,
        },
    }
}

fn event(step: u64, tool: String, status: ToolCallStatus, case: usize) -> ToolCallIr {
    ToolCallIr {
        tool_call_id: format!("call_{step}"),
        step,
        tool,
        status,
        args: json!({ "case_id": format!("case_{case}"), "customer_id": "cust_77" }),
        result: (status == ToolCallStatus::Completed)
            .then(|| json!({ "eligible": true, "report": "x".repeat(PAYLOAD_BYTES) })),
        error: None,
        metadata: ToolCallMetadata {
            agent_id: "agent".into(),
            run_id: "run".into(),
            timestamp: format!(
                "2026-09-{:02}T{:02}:{:02}:{:02}Z",
                1 + step / 86_400,
                (step / 3600) % 24,
                (step / 60) % 60,
                step % 60
            ),
            extra: BTreeMap::new(),
        },
    }
}

fn kernel(policies: usize, trace_len: usize, scope: ScopeIr) -> RustKernel {
    let mut kernel = RustKernel::new(&bundle(policies, scope)).unwrap();
    for step in 1..=trace_len as u64 {
        let tool = format!("verify_{}", step % 8);
        kernel
            .append_event(&event(
                step,
                tool,
                ToolCallStatus::Completed,
                step as usize % CASES,
            ))
            .unwrap();
    }
    kernel
}

fn scopes() -> [(&'static str, ScopeIr); 2] {
    [
        (
            "before",
            ScopeIr::Before {
                anchor: "event.step".into(),
            },
        ),
        (
            "within_steps_64",
            ScopeIr::WithinSteps {
                window: 64,
                anchor: "event.step".into(),
            },
        ),
    ]
}

fn bench_decide(c: &mut Criterion) {
    let mut group = c.benchmark_group("decide");
    for (scope_name, scope) in scopes() {
        for policies in [10usize, 1_000] {
            for trace_len in [10usize, 1_000, 10_000, 100_000] {
                let mut kernel = kernel(policies, trace_len, scope.clone());
                let proposed = event(
                    trace_len as u64 + 1,
                    "act_0".into(),
                    ToolCallStatus::Proposed,
                    (trace_len - 2) % CASES,
                );
                let snapshot_bytes = kernel.export_snapshot().unwrap().len();
                eprintln!(
                    "retained {scope_name} policies={policies} trace={trace_len}: {snapshot_bytes} snapshot bytes"
                );
                group.bench_with_input(
                    BenchmarkId::new(format!("{scope_name}/p{policies}"), trace_len),
                    &proposed,
                    |b, proposed| b.iter(|| kernel.decide(black_box(proposed)).unwrap()),
                );
            }
        }
    }
    group.finish();
}

fn bench_append(c: &mut Criterion) {
    let mut group = c.benchmark_group("append");
    for policies in [10usize, 1_000] {
        group.bench_function(BenchmarkId::new("p", policies), |b| {
            b.iter_batched(
                || kernel(policies, 1_000, scopes()[0].1.clone()),
                |mut kernel| {
                    kernel
                        .append_event(&event(
                            1_001,
                            "verify_1".into(),
                            ToolCallStatus::Completed,
                            3,
                        ))
                        .unwrap();
                    // Returned so the drop is not timed.
                    kernel
                },
                criterion::BatchSize::LargeInput,
            )
        });
    }
    group.finish();
}

criterion_group!(benches, bench_decide, bench_append);
criterion_main!(benches);
