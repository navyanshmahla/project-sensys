use super::{
    DecisionIr, KernelDecision, KernelError, MaelKernel, PolicyDecisionIr, RuntimeContext,
};
use crate::ir::{
    CompiledMaelBundleIr, CountCompareOp, EffectAction, PolicyRuleIr, PredicateIr, PredicateOp,
    Quantifier, RequirementIr, ScopeIr, ToolCallIr, ToolCallStatus,
};
use crate::value::{JsonValue, OperandIr};

#[derive(Debug, Clone)]
pub struct RustKernel {
    bundle: CompiledMaelBundleIr,
    trace: Vec<ToolCallIr>,
    context: RuntimeContext,
}

impl RustKernel {
    pub fn new_with_context(
        bundle: &CompiledMaelBundleIr,
        context: RuntimeContext,
    ) -> Result<Self, KernelError> {
        Ok(Self {
            bundle: bundle.clone(),
            trace: Vec::new(),
            context,
        })
    }

    pub fn trace(&self) -> &[ToolCallIr] {
        &self.trace
    }

    fn trigger_matches(&self, policy: &PolicyRuleIr, event: &ToolCallIr) -> bool {
        policy.trigger.tool == event.tool
            && event.status == ToolCallStatus::Proposed
            && policy
                .trigger
                .where_
                .iter()
                .all(|predicate| self.eval_predicate(event, None, predicate))
    }

    fn satisfies_policy(
        &self,
        policy: &PolicyRuleIr,
        event: &ToolCallIr,
    ) -> Result<bool, KernelError> {
        for requirement in &policy.requirements {
            if !self.satisfies_requirement(requirement, event)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn satisfies_requirement(
        &self,
        requirement: &RequirementIr,
        event: &ToolCallIr,
    ) -> Result<bool, KernelError> {
        match requirement.quantifier {
            Quantifier::Exists => {
                for candidate in &self.trace {
                    if self.candidate_satisfies(requirement, event, candidate)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Quantifier::None => {
                for candidate in &self.trace {
                    if self.candidate_satisfies(requirement, event, candidate)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Quantifier::Forall => {
                for candidate in &self.trace {
                    if self.in_candidate_scope(requirement, event, candidate)?
                        && !self.predicates_hold(requirement, event, candidate)
                    {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Quantifier::Count => {
                let Some(compare) = &requirement.compare else {
                    return Ok(false);
                };
                let count = self
                    .trace
                    .iter()
                    .map(|candidate| self.candidate_satisfies(requirement, event, candidate))
                    .collect::<Result<Vec<_>, _>>()?
                    .into_iter()
                    .filter(|satisfied| *satisfied)
                    .count();

                let Some(right) = self.eval_operand(event, None, &compare.right) else {
                    return Ok(false);
                };
                let Some(right) = json_to_u64(&right) else {
                    return Ok(false);
                };
                Ok(compare_count(count as u64, compare.op, right))
            }
        }
    }

    fn candidate_satisfies(
        &self,
        requirement: &RequirementIr,
        event: &ToolCallIr,
        candidate: &ToolCallIr,
    ) -> Result<bool, KernelError> {
        Ok(self.in_candidate_scope(requirement, event, candidate)?
            && self.predicates_hold(requirement, event, candidate))
    }

    fn in_candidate_scope(
        &self,
        requirement: &RequirementIr,
        event: &ToolCallIr,
        candidate: &ToolCallIr,
    ) -> Result<bool, KernelError> {
        if candidate.tool != requirement.pattern.tool
            || candidate.status != requirement.pattern.status
            || !agent_matches(requirement, candidate)
            || !scope_matches(&requirement.scope, event, candidate)?
        {
            return Ok(false);
        }

        Ok(true)
    }

    fn predicates_hold(
        &self,
        requirement: &RequirementIr,
        event: &ToolCallIr,
        candidate: &ToolCallIr,
    ) -> bool {
        requirement
            .where_
            .iter()
            .all(|predicate| self.eval_predicate(event, Some(candidate), predicate))
    }

    fn eval_predicate(
        &self,
        event: &ToolCallIr,
        candidate: Option<&ToolCallIr>,
        predicate: &PredicateIr,
    ) -> bool {
        match predicate.op {
            PredicateOp::Exists => {
                matches!(&predicate.left, OperandIr::Path { path } if self.resolve_path(event, candidate, path).is_some())
            }
            PredicateOp::NotExists => {
                matches!(&predicate.left, OperandIr::Path { path } if self.resolve_path(event, candidate, path).is_none())
            }
            _ => {
                let Some(left) = self.eval_operand(event, candidate, &predicate.left) else {
                    return false;
                };
                let Some(right) = predicate
                    .right
                    .as_ref()
                    .and_then(|operand| self.eval_operand(event, candidate, operand))
                else {
                    return false;
                };
                compare_values(&left, predicate.op, &right)
            }
        }
    }

    fn eval_operand(
        &self,
        event: &ToolCallIr,
        candidate: Option<&ToolCallIr>,
        operand: &OperandIr,
    ) -> Option<JsonValue> {
        match operand {
            OperandIr::Const { const_value } => Some(const_value.clone()),
            OperandIr::Path { path } => self.resolve_path(event, candidate, path),
        }
    }

    fn resolve_path(
        &self,
        event: &ToolCallIr,
        candidate: Option<&ToolCallIr>,
        path: &str,
    ) -> Option<JsonValue> {
        let mut segments = path.split('.');
        let root = segments.next()?;
        let rest = segments.collect::<Vec<_>>();

        match root {
            "event" => resolve_tool_call_path(event, &rest),
            "candidate" => candidate.and_then(|candidate| resolve_tool_call_path(candidate, &rest)),
            "env" => resolve_json_path(&self.context.env, &rest),
            _ => None,
        }
    }
}

impl MaelKernel for RustKernel {
    fn new(bundle: &CompiledMaelBundleIr) -> Result<Self, KernelError> {
        Self::new_with_context(bundle, RuntimeContext::default())
    }

    fn append_event(&mut self, event: &ToolCallIr) -> Result<(), KernelError> {
        if event.status == ToolCallStatus::Proposed {
            return Err(KernelError::ProposedEventCannotBeAppended);
        }
        self.trace.push(event.clone());
        Ok(())
    }

    fn decide(&mut self, proposed: &ToolCallIr) -> Result<KernelDecision, KernelError> {
        if proposed.status != ToolCallStatus::Proposed {
            return Ok(KernelDecision {
                decision: self.bundle.runtime_defaults.malformed_event.into(),
                policy_results: Vec::new(),
            });
        }

        let triggered = self
            .bundle
            .policy_bundle
            .policies
            .iter()
            .filter(|policy| self.trigger_matches(policy, proposed))
            .collect::<Vec<_>>();

        if triggered.is_empty() {
            return Ok(KernelDecision {
                decision: self.bundle.runtime_defaults.unmatched_tool.into(),
                policy_results: Vec::new(),
            });
        }

        let mut final_decision = DecisionIr::Allow;
        let mut policy_results = Vec::new();

        for policy in triggered {
            let passed = self.satisfies_policy(policy, proposed)?;
            let decision = effect_to_decision(if passed {
                policy.effect.on_pass
            } else {
                policy.effect.on_fail
            });
            final_decision = final_decision.max(decision);
            policy_results.push(PolicyDecisionIr {
                policy_id: policy.policy_id.clone(),
                passed,
                decision,
            });
        }

        Ok(KernelDecision {
            decision: final_decision,
            policy_results,
        })
    }
}

fn effect_to_decision(effect: EffectAction) -> DecisionIr {
    match effect {
        EffectAction::Allow => DecisionIr::Allow,
        EffectAction::Warn => DecisionIr::Warn,
        EffectAction::RequireHumanApproval => DecisionIr::RequireHumanApproval,
        EffectAction::Block => DecisionIr::Block,
    }
}

fn agent_matches(requirement: &RequirementIr, candidate: &ToolCallIr) -> bool {
    requirement.agent_ids.as_ref().is_none_or(|agents| {
        agents
            .iter()
            .any(|agent| agent == &candidate.metadata.agent_id)
    })
}

fn scope_matches(
    scope: &ScopeIr,
    event: &ToolCallIr,
    candidate: &ToolCallIr,
) -> Result<bool, KernelError> {
    match scope {
        ScopeIr::Before { anchor } if anchor == "event.step" => Ok(candidate.step < event.step),
        ScopeIr::Before { anchor } => {
            Err(KernelError::UnsupportedScope(format!("before {anchor}")))
        }
        ScopeIr::WithinSteps { window, anchor } if anchor == "event.step" => {
            Ok(candidate.step < event.step && event.step.saturating_sub(candidate.step) <= *window)
        }
        ScopeIr::WithinSteps { anchor, .. } => Err(KernelError::UnsupportedScope(format!(
            "within_steps {anchor}"
        ))),
        ScopeIr::WithinTime { window, anchor } if anchor == "event.metadata.timestamp" => {
            let event_time = parse_utc_timestamp_seconds(&event.metadata.timestamp)?;
            let candidate_time = parse_utc_timestamp_seconds(&candidate.metadata.timestamp)?;
            let window_seconds = parse_window_seconds(window)?;
            let delta = event_time - candidate_time;
            Ok(delta > 0 && delta <= window_seconds)
        }
        ScopeIr::WithinTime { anchor, .. } => Err(KernelError::UnsupportedScope(format!(
            "within_time {anchor}"
        ))),
    }
}

fn parse_utc_timestamp_seconds(value: &str) -> Result<i64, KernelError> {
    let value = value
        .strip_suffix('Z')
        .ok_or_else(|| KernelError::InvalidTimestamp(value.into()))?;
    let (date, time) = value
        .split_once('T')
        .ok_or_else(|| KernelError::InvalidTimestamp(value.into()))?;
    let mut date_parts = date.split('-');
    let year = parse_i64(date_parts.next(), value)?;
    let month = parse_i64(date_parts.next(), value)?;
    let day = parse_i64(date_parts.next(), value)?;
    if date_parts.next().is_some() {
        return Err(KernelError::InvalidTimestamp(value.into()));
    }

    let mut time_parts = time.split(':');
    let hour = parse_i64(time_parts.next(), value)?;
    let minute = parse_i64(time_parts.next(), value)?;
    let second = parse_i64(time_parts.next(), value)?;
    if time_parts.next().is_some() {
        return Err(KernelError::InvalidTimestamp(value.into()));
    }

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return Err(KernelError::InvalidTimestamp(value.into()));
    }

    Ok(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn parse_i64(value: Option<&str>, full_timestamp: &str) -> Result<i64, KernelError> {
    value
        .ok_or_else(|| KernelError::InvalidTimestamp(full_timestamp.into()))?
        .parse::<i64>()
        .map_err(|_| KernelError::InvalidTimestamp(full_timestamp.into()))
}

// Howard Hinnant's days-from-civil algorithm. It returns days since Unix epoch.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_window_seconds(value: &str) -> Result<i64, KernelError> {
    let (number, multiplier) = if let Some(number) = value.strip_suffix("ms") {
        (number, 0)
    } else if let Some(number) = value.strip_suffix('s') {
        (number, 1)
    } else if let Some(number) = value.strip_suffix('m') {
        (number, 60)
    } else if let Some(number) = value.strip_suffix('h') {
        (number, 60 * 60)
    } else if let Some(number) = value.strip_suffix('d') {
        (number, 60 * 60 * 24)
    } else {
        return Err(KernelError::InvalidTimeWindow(value.into()));
    };

    let parsed = number
        .parse::<i64>()
        .map_err(|_| KernelError::InvalidTimeWindow(value.into()))?;
    if multiplier == 0 {
        Ok((parsed + 999) / 1000)
    } else {
        Ok(parsed * multiplier)
    }
}

fn resolve_tool_call_path(call: &ToolCallIr, path: &[&str]) -> Option<JsonValue> {
    match path {
        ["step"] => Some(JsonValue::Number(call.step.into())),
        ["tool"] => Some(JsonValue::String(call.tool.clone())),
        ["status"] => serde_json::to_value(call.status).ok(),
        ["tool_call_id"] => Some(JsonValue::String(call.tool_call_id.clone())),
        ["args", rest @ ..] => resolve_json_path(&call.args, rest),
        ["result", rest @ ..] => call
            .result
            .as_ref()
            .and_then(|result| resolve_json_path(result, rest)),
        ["error", rest @ ..] => call
            .error
            .as_ref()
            .and_then(|error| resolve_json_path(error, rest)),
        ["metadata", rest @ ..] => resolve_metadata_path(call, rest),
        _ => None,
    }
}

fn resolve_metadata_path(call: &ToolCallIr, path: &[&str]) -> Option<JsonValue> {
    match path {
        ["agent_id"] => Some(JsonValue::String(call.metadata.agent_id.clone())),
        ["run_id"] => Some(JsonValue::String(call.metadata.run_id.clone())),
        ["timestamp"] => Some(JsonValue::String(call.metadata.timestamp.clone())),
        [field, rest @ ..] => call
            .metadata
            .extra
            .get(*field)
            .and_then(|value| resolve_json_path(value, rest)),
        [] => None,
    }
}

fn resolve_json_path(value: &JsonValue, path: &[&str]) -> Option<JsonValue> {
    if path.is_empty() {
        return Some(value.clone());
    }

    let (head, rest) = path.split_first()?;
    match value {
        JsonValue::Object(object) => object
            .get(*head)
            .and_then(|value| resolve_json_path(value, rest)),
        JsonValue::Array(values) => head
            .parse::<usize>()
            .ok()
            .and_then(|index| values.get(index))
            .and_then(|value| resolve_json_path(value, rest)),
        _ => None,
    }
}

fn compare_values(left: &JsonValue, op: PredicateOp, right: &JsonValue) -> bool {
    match op {
        PredicateOp::Eq => json_eq(left, right),
        PredicateOp::Neq => !json_eq(left, right),
        PredicateOp::Gt => numeric_compare(left, right, |left, right| left > right),
        PredicateOp::Gte => numeric_compare(left, right, |left, right| left >= right),
        PredicateOp::Lt => numeric_compare(left, right, |left, right| left < right),
        PredicateOp::Lte => numeric_compare(left, right, |left, right| left <= right),
        PredicateOp::In => match right {
            JsonValue::Array(values) => values.iter().any(|value| json_eq(left, value)),
            _ => false,
        },
        PredicateOp::NotIn => match right {
            JsonValue::Array(values) => values.iter().all(|value| !json_eq(left, value)),
            _ => false,
        },
        PredicateOp::Exists | PredicateOp::NotExists => false,
    }
}

fn json_eq(left: &JsonValue, right: &JsonValue) -> bool {
    match (left.as_f64(), right.as_f64()) {
        (Some(left), Some(right)) => left == right,
        _ => left == right,
    }
}

fn numeric_compare<F>(left: &JsonValue, right: &JsonValue, compare: F) -> bool
where
    F: FnOnce(f64, f64) -> bool,
{
    match (left.as_f64(), right.as_f64()) {
        (Some(left), Some(right)) => compare(left, right),
        _ => false,
    }
}

fn json_to_u64(value: &JsonValue) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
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
