//! Policy evaluation over the compiled plan and per-run state. Values are
//! resolved by reference; nothing on the hot path copies event data.

use super::plan::{
    COperand, CPath, CPolicy, CPredicate, CRequirement, CScope, CompiledPlan, Root, Seg,
};
use super::projection::status_str;
use super::state::{Bucket, RunState, StoredEvent};
use super::{
    DecideMode, DecisionCertificateIr, DecisionIr, KernelDecision, PolicyCertificateIr,
    PolicyDecisionIr, RequirementCertificateIr,
};
use crate::ir::{CountCompareOp, PredicateOp, Quantifier, ToolCallIr};
use crate::value::JsonValue;
use serde_json::Number;
use std::cmp::Ordering;

/// A resolved operand, borrowed from the event, candidate, environment or plan.
#[derive(Debug, Clone, Copy)]
pub(crate) enum View<'a> {
    Json(&'a JsonValue),
    U64(u64),
    Str(&'a str),
}

pub(crate) fn resolve<'a>(
    path: &CPath,
    event: &'a ToolCallIr,
    candidate: Option<&'a ToolCallIr>,
    env: &'a JsonValue,
) -> Option<View<'a>> {
    match path.root? {
        Root::Event => resolve_call(event, &path.segs),
        Root::Candidate => resolve_call(candidate?, &path.segs),
        Root::Env => resolve_json(env, &path.segs),
    }
}

fn resolve_call<'a>(call: &'a ToolCallIr, segs: &[Seg]) -> Option<View<'a>> {
    let (head, rest) = segs.split_first()?;
    match (&*head.key, rest.is_empty()) {
        ("step", true) => Some(View::U64(call.step)),
        ("tool", true) => Some(View::Str(&call.tool)),
        ("status", true) => Some(View::Str(status_str(call.status))),
        ("tool_call_id", true) => Some(View::Str(&call.tool_call_id)),
        ("args", _) => resolve_json(&call.args, rest),
        ("result", _) => resolve_json(call.result.as_ref()?, rest),
        ("error", _) => resolve_json(call.error.as_ref()?, rest),
        ("metadata", _) => {
            let (field, rest) = rest.split_first()?;
            match (&*field.key, rest.is_empty()) {
                ("agent_id", true) => Some(View::Str(&call.metadata.agent_id)),
                ("run_id", true) => Some(View::Str(&call.metadata.run_id)),
                ("timestamp", true) => Some(View::Str(&call.metadata.timestamp)),
                (key, _) => resolve_json(call.metadata.extra.get(key)?, rest),
            }
        }
        _ => None,
    }
}

fn resolve_json<'a>(mut value: &'a JsonValue, segs: &[Seg]) -> Option<View<'a>> {
    for seg in segs {
        value = match value {
            JsonValue::Object(object) => object.get(&*seg.key)?,
            JsonValue::Array(items) => items.get(seg.index?)?,
            _ => return None,
        };
    }
    Some(View::Json(value))
}

fn operand<'a>(
    operand: &'a COperand,
    event: &'a ToolCallIr,
    candidate: Option<&'a ToolCallIr>,
    env: &'a JsonValue,
) -> Option<View<'a>> {
    match operand {
        COperand::Const(value) => Some(View::Json(value)),
        COperand::Path(path) => resolve(path, event, candidate, env),
    }
}

fn eval_predicate(
    predicate: &CPredicate,
    event: &ToolCallIr,
    candidate: Option<&ToolCallIr>,
    env: &JsonValue,
) -> bool {
    match predicate.op {
        PredicateOp::Exists => matches!(&predicate.left, COperand::Path(path)
            if resolve(path, event, candidate, env).is_some()),
        PredicateOp::NotExists => matches!(&predicate.left, COperand::Path(path)
            if resolve(path, event, candidate, env).is_none()),
        op => {
            let Some(left) = operand(&predicate.left, event, candidate, env) else {
                return false;
            };
            let Some(right) = predicate
                .right
                .as_ref()
                .and_then(|right| operand(right, event, candidate, env))
            else {
                return false;
            };
            compare_views(left, op, right)
        }
    }
}

fn compare_views(left: View<'_>, op: PredicateOp, right: View<'_>) -> bool {
    match op {
        PredicateOp::Eq => view_eq(left, right),
        PredicateOp::Neq => !view_eq(left, right),
        PredicateOp::Gt => view_cmp(left, right).is_some_and(Ordering::is_gt),
        PredicateOp::Gte => view_cmp(left, right).is_some_and(Ordering::is_ge),
        PredicateOp::Lt => view_cmp(left, right).is_some_and(Ordering::is_lt),
        PredicateOp::Lte => view_cmp(left, right).is_some_and(Ordering::is_le),
        PredicateOp::In => match right {
            View::Json(JsonValue::Array(values)) => {
                values.iter().any(|value| view_eq(left, View::Json(value)))
            }
            _ => false,
        },
        PredicateOp::NotIn => match right {
            View::Json(JsonValue::Array(values)) => {
                values.iter().all(|value| !view_eq(left, View::Json(value)))
            }
            _ => false,
        },
        PredicateOp::Exists | PredicateOp::NotExists => false,
    }
}

fn view_number(view: View<'_>) -> Option<Number> {
    match view {
        View::U64(value) => Some(value.into()),
        View::Json(JsonValue::Number(number)) => Some(number.clone()),
        _ => None,
    }
}

fn view_eq(left: View<'_>, right: View<'_>) -> bool {
    if let (Some(left), Some(right)) = (view_number(left), view_number(right)) {
        return cmp_numbers(&left, &right) == Some(Ordering::Equal);
    }
    match (left, right) {
        (View::Str(left), View::Str(right)) => left == right,
        (View::Str(left), View::Json(JsonValue::String(right)))
        | (View::Json(JsonValue::String(right)), View::Str(left)) => left == right,
        (View::Json(left), View::Json(right)) => json_eq(left, right),
        _ => false,
    }
}

fn view_cmp(left: View<'_>, right: View<'_>) -> Option<Ordering> {
    cmp_numbers(&view_number(left)?, &view_number(right)?)
}

/// Structural equality where numbers compare by value at every depth.
fn json_eq(left: &JsonValue, right: &JsonValue) -> bool {
    match (left, right) {
        (JsonValue::Number(left), JsonValue::Number(right)) => {
            cmp_numbers(left, right) == Some(Ordering::Equal)
        }
        (JsonValue::Array(left), JsonValue::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(l, r)| json_eq(l, r))
        }
        (JsonValue::Object(left), JsonValue::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|((lk, lv), (rk, rv))| lk == rk && json_eq(lv, rv))
        }
        _ => left == right,
    }
}

/// Exact numeric ordering: integers never round through `f64`.
fn cmp_numbers(left: &Number, right: &Number) -> Option<Ordering> {
    match (number_as_i128(left), number_as_i128(right)) {
        (Some(left), Some(right)) => Some(left.cmp(&right)),
        (Some(int), None) => cmp_int_float(int, right.as_f64()?),
        (None, Some(int)) => cmp_int_float(int, left.as_f64()?).map(Ordering::reverse),
        (None, None) => left.as_f64()?.partial_cmp(&right.as_f64()?),
    }
}

fn number_as_i128(value: &Number) -> Option<i128> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
}

/// Every i64/u64 lies strictly inside ±2^65.
const INT_LIMIT: f64 = 36_893_488_147_419_103_232.0;

fn cmp_int_float(int: i128, float: f64) -> Option<Ordering> {
    if float.is_nan() {
        return None;
    }
    if float >= INT_LIMIT {
        return Some(Ordering::Less);
    }
    if float <= -INT_LIMIT {
        return Some(Ordering::Greater);
    }
    let whole = float.trunc();
    match int.cmp(&(whole as i128)) {
        Ordering::Equal if float > whole => Some(Ordering::Less),
        Ordering::Equal if float < whole => Some(Ordering::Greater),
        ordering => Some(ordering),
    }
}

/// Canonical bytes such that `encode_key(a) == encode_key(b)` iff `view_eq(a, b)`.
pub(crate) fn encode_key(view: &View<'_>, out: &mut Vec<u8>) {
    match *view {
        View::U64(value) => encode_int(value as i128, out),
        View::Str(value) => encode_str(value, out),
        View::Json(value) => encode_json(value, out),
    }
}

fn encode_int(value: i128, out: &mut Vec<u8>) {
    out.push(2);
    out.extend_from_slice(&value.to_be_bytes());
}

fn encode_str(value: &str, out: &mut Vec<u8>) {
    out.push(4);
    out.extend_from_slice(&(value.len() as u64).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn encode_json(value: &JsonValue, out: &mut Vec<u8>) {
    match value {
        JsonValue::Null => out.push(0),
        JsonValue::Bool(value) => out.extend_from_slice(&[1, *value as u8]),
        JsonValue::Number(number) => match number_as_i128(number) {
            Some(int) => encode_int(int, out),
            None => {
                let float = number.as_f64().unwrap_or(f64::NAN);
                if float.fract() == 0.0 && float.abs() < INT_LIMIT {
                    encode_int(float as i128, out);
                } else {
                    out.push(3);
                    out.extend_from_slice(&float.to_bits().to_be_bytes());
                }
            }
        },
        JsonValue::String(value) => encode_str(value, out),
        JsonValue::Array(items) => {
            out.push(5);
            out.extend_from_slice(&(items.len() as u64).to_be_bytes());
            for item in items {
                encode_json(item, out);
            }
        }
        JsonValue::Object(object) => {
            out.push(6);
            out.extend_from_slice(&(object.len() as u64).to_be_bytes());
            for (key, value) in object {
                encode_str(key, out);
                encode_json(value, out);
            }
        }
    }
}

struct Proposed<'a> {
    event: &'a ToolCallIr,
    ts: i64,
    env: &'a JsonValue,
}

fn agent_matches(requirement: &CRequirement, candidate: &ToolCallIr) -> bool {
    requirement.agents.as_ref().is_none_or(|agents| {
        agents
            .iter()
            .any(|agent| **agent == *candidate.metadata.agent_id)
    })
}

fn in_scope(scope: CScope, proposed: &Proposed<'_>, candidate: &StoredEvent) -> bool {
    let (event_step, candidate_step) = (proposed.event.step, candidate.event().step);
    candidate_step < event_step
        && match scope {
            CScope::Before => true,
            CScope::WithinSteps(window) => event_step - candidate_step <= window,
            CScope::WithinTime(window) => {
                proposed.ts >= candidate.ts && proposed.ts - candidate.ts <= window
            }
        }
}

/// Index of the first bucket event that can be in scope. Steps and
/// timestamps are non-decreasing within a bucket.
fn scope_start(bucket: &Bucket, scope: CScope, proposed: &Proposed<'_>) -> usize {
    match scope {
        CScope::Before => 0,
        CScope::WithinSteps(window) => {
            let min = proposed.event.step.saturating_sub(window);
            bucket
                .events
                .partition_point(|event| event.event().step < min)
        }
        CScope::WithinTime(window) => {
            let min = proposed.ts.saturating_sub(window);
            bucket.events.partition_point(|event| event.ts < min)
        }
    }
}

fn predicates_hold(
    requirement: &CRequirement,
    proposed: &Proposed<'_>,
    candidate: &ToolCallIr,
) -> bool {
    requirement
        .predicates
        .iter()
        .all(|predicate| eval_predicate(predicate, proposed.event, Some(candidate), proposed.env))
}

fn count_rhs(requirement: &CRequirement, proposed: &Proposed<'_>) -> Option<(CountCompareOp, u64)> {
    let (op, right) = requirement.compare.as_ref()?;
    let value = match operand(right, proposed.event, None, proposed.env)? {
        View::U64(value) => value,
        View::Json(value) => value
            .as_u64()
            .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))?,
        View::Str(_) => return None,
    };
    Some((*op, value))
}

fn compare_count(left: u64, op: CountCompareOp, right: u64) -> bool {
    match op {
        CountCompareOp::Eq => left == right,
        CountCompareOp::Neq => left != right,
        CountCompareOp::Gt => left > right,
        CountCompareOp::Gte => left >= right,
        CountCompareOp::Lt => left < right,
        CountCompareOp::Lte => left <= right,
    }
}

fn certificate(requirement: &CRequirement, passed: bool) -> RequirementCertificateIr {
    RequirementCertificateIr {
        requirement_id: requirement.id.to_string(),
        quantifier: requirement.quantifier,
        passed,
        candidate_event_ids: Vec::new(),
        witness_event_ids: Vec::new(),
        failed_predicate_indexes: Vec::new(),
    }
}

/// Fast path: join lookup when possible, newest first, stopping as soon as the
/// quantifier is decided. Reports at most the deciding witness.
fn evaluate_fast(
    requirement: &CRequirement,
    bucket: &Bucket,
    proposed: &Proposed<'_>,
) -> RequirementCertificateIr {
    let count_rhs = match requirement.quantifier {
        Quantifier::Count => match count_rhs(requirement, proposed) {
            Some(rhs) => Some(rhs),
            None => return certificate(requirement, false),
        },
        _ => None,
    };

    let use_join = requirement.quantifier != Quantifier::Forall;
    let join_seqs = match (&requirement.join, use_join) {
        (Some(join), true) => {
            let Some(probe) = operand(&join.probe, proposed.event, None, proposed.env) else {
                // The join predicate can never hold, so no candidate is a witness.
                let passed = match requirement.quantifier {
                    Quantifier::Exists => false,
                    Quantifier::None => true,
                    _ => count_rhs.is_some_and(|(op, rhs)| compare_count(0, op, rhs)),
                };
                return certificate(requirement, passed);
            };
            let mut key = Vec::new();
            encode_key(&probe, &mut key);
            Some(bucket.joins[join.index].get(key.as_slice()))
        }
        _ => None,
    };

    let window = !matches!(requirement.scope, CScope::Before);
    let start = scope_start(bucket, requirement.scope, proposed);
    let candidates: Box<dyn Iterator<Item = &StoredEvent>> = match join_seqs {
        Some(Some(seqs)) => Box::new(seqs.iter().rev().map_while(|&seq| bucket.get(seq))),
        Some(None) => Box::new(std::iter::empty()),
        None => Box::new(bucket.events.range(start..).rev()),
    };

    let mut witness: Option<&StoredEvent> = None;
    let mut count = 0u64;
    for candidate in candidates {
        if !in_scope(requirement.scope, proposed, candidate) {
            if window {
                break;
            }
            continue;
        }
        if !agent_matches(requirement, candidate.event()) {
            continue;
        }
        let holds = predicates_hold(requirement, proposed, candidate.event());
        match requirement.quantifier {
            Quantifier::Exists | Quantifier::None if holds => {
                witness = Some(candidate);
                break;
            }
            Quantifier::Forall if !holds => {
                witness = Some(candidate);
                break;
            }
            Quantifier::Count if holds => count += 1,
            _ => {}
        }
    }

    let passed = match requirement.quantifier {
        Quantifier::Exists => witness.is_some(),
        Quantifier::None | Quantifier::Forall => witness.is_none(),
        Quantifier::Count => count_rhs.is_some_and(|(op, rhs)| compare_count(count, op, rhs)),
    };
    let mut cert = certificate(requirement, passed);
    if let Some(witness) = witness {
        cert.witness_event_ids.push(witness.id.to_string());
    }
    cert
}

/// Audit path: every in-scope candidate in step order, with witnesses and
/// failed predicate indexes.
fn evaluate_full(
    requirement: &CRequirement,
    bucket: &Bucket,
    proposed: &Proposed<'_>,
) -> RequirementCertificateIr {
    let mut cert = certificate(requirement, false);
    let start = scope_start(bucket, requirement.scope, proposed);
    for candidate in bucket.events.range(start..) {
        if !in_scope(requirement.scope, proposed, candidate)
            || !agent_matches(requirement, candidate.event())
        {
            continue;
        }
        cert.candidate_event_ids.push(candidate.id.to_string());
        let mut all_hold = true;
        for (index, predicate) in requirement.predicates.iter().enumerate() {
            if !eval_predicate(
                predicate,
                proposed.event,
                Some(candidate.event()),
                proposed.env,
            ) {
                all_hold = false;
                if !cert.failed_predicate_indexes.contains(&index) {
                    cert.failed_predicate_indexes.push(index);
                }
            }
        }
        if all_hold {
            cert.witness_event_ids.push(candidate.id.to_string());
        }
    }

    cert.passed = match requirement.quantifier {
        Quantifier::Exists => !cert.witness_event_ids.is_empty(),
        Quantifier::None => cert.witness_event_ids.is_empty(),
        Quantifier::Forall => cert.candidate_event_ids.len() == cert.witness_event_ids.len(),
        Quantifier::Count => count_rhs(requirement, proposed)
            .is_some_and(|(op, rhs)| compare_count(cert.witness_event_ids.len() as u64, op, rhs)),
    };
    cert
}

fn trigger_matches(policy: &CPolicy, proposed: &Proposed<'_>) -> bool {
    policy
        .trigger_where
        .iter()
        .all(|predicate| eval_predicate(predicate, proposed.event, None, proposed.env))
}

fn empty_decision(
    state: &RunState,
    proposed: &ToolCallIr,
    decision: DecisionIr,
    mode: DecideMode,
) -> KernelDecision {
    KernelDecision {
        decision,
        policy_results: Vec::new(),
        certificate: DecisionCertificateIr::empty(proposed, decision, state, mode),
    }
}

pub(crate) fn decide(
    state: &mut RunState,
    env: &JsonValue,
    event: &ToolCallIr,
    mode: DecideMode,
) -> KernelDecision {
    let plan: &CompiledPlan = &state.plan.clone();
    let Ok(ts) = state.check_proposed(event) else {
        return empty_decision(state, event, plan.malformed_event, mode);
    };
    let proposed = Proposed { event, ts, env };

    let triggered: Vec<&CPolicy> = plan
        .triggered(&event.tool)
        .iter()
        .map(|&index| &plan.policies[index as usize])
        .filter(|policy| trigger_matches(policy, &proposed))
        .collect();
    if triggered.is_empty() {
        return empty_decision(state, event, plan.unmatched_tool, mode);
    }

    for requirement in triggered
        .iter()
        .flat_map(|policy| policy.requirements.iter())
    {
        state.evict(requirement.bucket);
    }

    let mut final_decision = DecisionIr::Allow;
    let mut policy_results = Vec::with_capacity(triggered.len());
    let mut policy_certificates = Vec::with_capacity(triggered.len());
    for policy in triggered {
        let requirements: Vec<RequirementCertificateIr> = policy
            .requirements
            .iter()
            .map(|requirement| {
                let bucket = &state.buckets[requirement.bucket];
                match mode {
                    DecideMode::Fast => evaluate_fast(requirement, bucket, &proposed),
                    DecideMode::Full => evaluate_full(requirement, bucket, &proposed),
                }
            })
            .collect();
        let passed = requirements.iter().all(|requirement| requirement.passed);
        let decision = if passed {
            policy.on_pass
        } else {
            policy.on_fail
        };
        final_decision = final_decision.max(decision);
        policy_results.push(PolicyDecisionIr {
            policy_id: policy.id.to_string(),
            passed,
            decision,
        });
        policy_certificates.push(PolicyCertificateIr {
            policy_id: policy.id.to_string(),
            passed,
            decision,
            requirements,
        });
    }

    let mut certificate = DecisionCertificateIr::empty(event, final_decision, state, mode);
    certificate.triggered_policies = policy_certificates;
    KernelDecision {
        decision: final_decision,
        policy_results,
        certificate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn key(value: &JsonValue) -> Vec<u8> {
        let mut out = Vec::new();
        encode_key(&View::Json(value), &mut out);
        out
    }

    fn json_value() -> impl Strategy<Value = JsonValue> {
        let leaf = prop_oneof![
            Just(JsonValue::Null),
            any::<bool>().prop_map(JsonValue::from),
            (-3i64..3).prop_map(JsonValue::from),
            (-12i64..12).prop_map(|q| json!(q as f64 / 4.0)),
            Just(json!(-0.0)),
            Just(json!(u64::MAX)),
            Just(json!(1e300)),
            prop_oneof![Just("a"), Just("b")].prop_map(JsonValue::from),
        ];
        leaf.prop_recursive(2, 8, 3, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..3).prop_map(JsonValue::from),
                prop::collection::btree_map(prop_oneof![Just("k"), Just("j")], inner, 0..2)
                    .prop_map(|map| json!(map)),
            ]
        })
    }

    #[test]
    fn join_keys_normalize_equal_numbers() {
        assert_eq!(key(&json!(2)), key(&json!(2.0)));
        assert_eq!(key(&json!(0)), key(&json!(-0.0)));
        assert_eq!(
            key(&json!([1, { "k": 2.0 }])),
            key(&json!([1.0, { "k": 2 }]))
        );
        assert_ne!(
            key(&json!(9007199254740993u64)),
            key(&json!(9007199254740992u64))
        );
        let mut str_key = Vec::new();
        encode_key(&View::Str("a"), &mut str_key);
        assert_eq!(str_key, key(&json!("a")));
        let mut step_key = Vec::new();
        encode_key(&View::U64(7), &mut step_key);
        assert_eq!(step_key, key(&json!(7.0)));
    }

    proptest! {
        #[test]
        fn join_key_equality_matches_view_eq(left in json_value(), right in json_value()) {
            prop_assert_eq!(
                key(&left) == key(&right),
                view_eq(View::Json(&left), View::Json(&right))
            );
        }
    }
}
