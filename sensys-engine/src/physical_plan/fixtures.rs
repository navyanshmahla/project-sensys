//! Shared policies, synthetic events and compilation for executor tests.
//! Event shapes match the earlier stress harness so counted work stays comparable.
use super::{
    ir::PhysicalProgramPlan,
    planner::{build_physical_plan, PlanningMode},
    validate::validate_physical_plan,
};
use crate::incremental_plan::build_incremental_plan;
use crate::logical_plan::planner::build_logical_plan;
use crate::optimizer::{
    reference::{Event, EventStatus, Input, Value},
    search::{optimize, OptimizerOptions},
};
use crate::policy_ir::CompiledPolicyProgramIr;
use crate::{compile_sensys_v2_source, LoweringContext};
use num_bigint::BigInt;
use std::collections::BTreeMap;

pub(super) const SCHEMA: &str = "SENSYS 2
TOOL risk_signal { ARGS { customer: string amount: number divisor: number note: number? } RESULT { ok: boolean } }
TOOL send_payment { ARGS { customer: string amount: number divisor: number } RESULT { ok: boolean } }
ENV { limit: number } AGENTS { worker supervisor }";

/// Policies measured by the scaling tests and benchmarks.
pub(super) const FIXTURES: [(&str, &str); 4] = [
    ("customer_sum", include_str!("fixtures/customer_sum.sensys")),
    (
        "weighted_exposure",
        include_str!("fixtures/weighted_exposure.sensys"),
    ),
    (
        "recent_customer_exposure",
        include_str!("fixtures/recent_customer_exposure.sensys"),
    ),
    (
        "latest_evidence",
        include_str!("fixtures/latest_evidence.sensys"),
    ),
];

/// Insert `RUNTIME { MAX_LATENESS: <duration> }` into a fixture or generated policy.
pub(super) fn with_lateness(text: &str, lateness: &str) -> String {
    let marker = "AGENTS { worker supervisor }";
    assert!(text.contains(marker));
    text.replacen(
        marker,
        &format!("{marker}\nRUNTIME {{ MAX_LATENESS: {lateness} }}"),
        1,
    )
}

/// Bodies for the growing-key-space (churn) stream: every event opens a new
/// group or bucket, so expiry of inactive keys is what keeps work bounded.
pub(super) const CHURN_BODIES: [(&str, &str); 3] = [
    (
        "churn_partitioned_window",
        "LET g = SELECT ALL { a: r.args.amount n: COUNT() } FROM risk_signal.COMPLETED AS r WHERE r.args.customer == event.args.customer WITHIN 3 STEPS GROUP BY r.args.amount REQUIRE ALL(v IN g, v.n < env.limit)",
    ),
    (
        "churn_grouped_window",
        "LET g = SELECT ALL { a: r.args.amount n: COUNT() } FROM risk_signal.COMPLETED AS r WITHIN 3 STEPS GROUP BY r.args.amount REQUIRE ALL(v IN g, v.n < env.limit)",
    ),
    (
        "churn_keyed_window",
        "LET rows = SELECT ALL r.args.amount FROM risk_signal.COMPLETED AS r WHERE r.args.customer == event.args.customer WITHIN 12s REQUIRE ALL(v IN rows, v < env.limit)",
    ),
];

/// Policy bodies exercising each specialised access path over the schema above.
pub(super) const BODIES: [&str; 6] = [
    "LET rows = SELECT ALL r.args.amount FROM risk_signal.COMPLETED AS r WHERE r.args.customer == event.args.customer WITHIN 3 STEPS REQUIRE ALL(v IN rows, v < env.limit)",
    "LET n = SELECT COUNT() FROM risk_signal.COMPLETED AS r WHERE r.args.customer == event.args.customer WITHIN 5s REQUIRE n < env.limit",
    "LET s = SELECT { n: COUNT() total: SUM(r.args.amount) low: MIN(r.args.amount) high: MAX(r.args.amount) } FROM risk_signal.COMPLETED AS r WHERE r.args.customer == event.args.customer WITHIN 5s REQUIRE s.total < env.limit",
    "LET rows = SELECT ALL r.args.amount FROM risk_signal.COMPLETED AS r WITHIN 4s REQUIRE ALL(v IN rows, v < env.limit)",
    "LET rows = SELECT ALL a.args.amount FROM risk_signal.COMPLETED AS a JOIN send_payment.COMPLETED AS b ON a.args.customer == b.args.customer AND b.args.amount > event.args.amount WITHIN 3s REQUIRE rows EXISTS",
    "LET latest = SELECT LATEST r FROM risk_signal.COMPLETED AS r WHERE r.args.customer == event.args.customer BEFORE event.step LET ratios = SELECT DISTINCT r.args.amount / r.args.divisor FROM risk_signal.COMPLETED AS r WHERE r.args.customer == event.args.customer WITHIN 6s REQUIRE latest EXISTS REQUIRE ALL(x IN ratios, x < env.limit)",
];

pub(super) fn policy(body: &str) -> String {
    format!(
        "{SCHEMA}
POLICY generated {{ WHEN send_payment.PROPOSED {body} ON PASS ALLOW ON FAIL BLOCK ON MISSING WARN ON ERROR REQUIRE_HUMAN_APPROVAL }}"
    )
}

pub(super) fn compile(text: &str) -> (CompiledPolicyProgramIr, PhysicalProgramPlan) {
    let ir = compile_sensys_v2_source(
        text,
        LoweringContext {
            policy_bundle_id: "fixture".into(),
            version: "2".into(),
            environment_id: "synthetic".into(),
        },
    )
    .unwrap();
    let logical = build_logical_plan(&ir).unwrap();
    let optimized = optimize(&logical, &OptimizerOptions::default()).unwrap();
    let incremental = build_incremental_plan(&optimized.alternatives.last().unwrap().plan).unwrap();
    let plan = build_physical_plan(&incremental).unwrap().plan;
    validate_physical_plan(&incremental, &plan, PlanningMode::Standard).unwrap();
    (ir, plan)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Spec {
    pub risk: bool,
    pub customer: u64,
    pub amount: i64,
    pub divisor: i64,
    pub note: bool,
    pub failed: bool,
}

pub(super) fn build(step: u64, timestamp: i64, spec: Spec) -> Event {
    let status = if spec.failed {
        EventStatus::Failed
    } else {
        EventStatus::Completed
    };
    let mut args = BTreeMap::from([
        (
            "customer".into(),
            Value::String(format!("customer_{}", spec.customer)),
        ),
        ("amount".into(), Value::number(spec.amount)),
        ("divisor".into(), Value::number(spec.divisor)),
    ]);
    if spec.risk && spec.note {
        args.insert("note".into(), Value::number(spec.amount));
    }
    let mut payload = BTreeMap::from([
        ("args".into(), Value::Record(args)),
        (
            "metadata".into(),
            Value::record([
                (
                    "agent_id",
                    Value::String(
                        if step.is_multiple_of(2) {
                            "supervisor"
                        } else {
                            "worker"
                        }
                        .into(),
                    ),
                ),
                ("run_id", Value::String("run".into())),
            ]),
        ),
    ]);
    if spec.failed {
        payload.insert("result".into(), Value::Null);
        payload.insert(
            "error".into(),
            Value::record([("message", Value::String("synthetic failure".into()))]),
        );
    } else {
        payload.insert(
            "result".into(),
            Value::record([("ok", Value::Boolean(spec.amount >= 0))]),
        );
        payload.insert("error".into(), Value::Null);
    }
    Event {
        tool: if spec.risk {
            "risk_signal"
        } else {
            "send_payment"
        }
        .into(),
        status,
        step,
        timestamp: timestamp.into(),
        tool_call_id: format!("e{step}"),
        payload,
    }
}

/// Deterministic stream: alternating risk_signal/send_payment, customers
/// round-robin over `keys`, every fourth payment failed, one event per second.
pub(super) fn generated(step: u64, keys: u64) -> Event {
    let pair = (step - 1) / 2;
    let risk = step % 2 == 1;
    build(
        step,
        step as i64 * 1_000_000_000,
        Spec {
            risk,
            customer: pair % keys,
            amount: (pair % 3 + 1) as i64,
            divisor: 1,
            note: true,
            failed: !risk && pair % 4 == 2,
        },
    )
}

/// Like `generated`, but wall-clock time jitters out of step order by up to
/// two seconds with period 4 (a divisor of the scaling test's period).
pub(super) fn generated_skewed(step: u64, keys: u64) -> Event {
    let mut e = generated(step, keys);
    let jitter = [0i64, 2, -1, 1][(step % 4) as usize] * 1_000_000_000;
    e.timestamp = BigInt::from(step as i64 * 1_000_000_000 + jitter);
    if let Some(Value::Record(metadata)) = e.payload.get_mut("metadata") {
        metadata.insert("timestamp".into(), Value::Timestamp(e.timestamp.clone()));
    }
    e
}

/// Every event is a completed risk_signal for a fresh customer with a fresh
/// amount: the key space grows with history.
pub(super) fn generated_churn(step: u64) -> Event {
    build(
        step,
        step as i64 * 1_000_000_000,
        Spec {
            risk: true,
            customer: step,
            amount: step as i64,
            divisor: 1,
            note: true,
            failed: false,
        },
    )
}

pub(super) fn proposed(step: u64, timestamp: i64, customer: &str, amount: i64) -> Event {
    let mut e = build(
        step,
        timestamp,
        Spec {
            risk: false,
            customer: 0,
            amount,
            divisor: 1,
            note: false,
            failed: false,
        },
    );
    e.status = EventStatus::Proposed;
    if let Some(Value::Record(args)) = e.payload.get_mut("args") {
        args.insert("customer".into(), Value::String(customer.into()));
    }
    e.payload.insert("result".into(), Value::Null);
    e.payload.insert("error".into(), Value::Null);
    e
}

pub(super) fn context(
    history: &[Event],
    step: u64,
    timestamp: i64,
    customer: &str,
    limit: i64,
) -> Input {
    Input {
        history: history.to_vec(),
        event: proposed(step, timestamp, customer, 2),
        environment: Value::record([("limit", Value::number(limit))]),
    }
}
