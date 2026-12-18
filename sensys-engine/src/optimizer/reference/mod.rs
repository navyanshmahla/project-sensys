//! Test-only reference semantics for valid programs.
//!
//! Evaluation is lazy: only values a consumer demands are computed, and only
//! demanded values can produce MISSING or ERROR. `binding EXISTS` evaluates the
//! row-determining stages (sources, scope, joins, WHERE, grouping, HAVING) and
//! never the ordering keys or the SELECT projection.
//!
//! The two interpreters walk their respective representations independently;
//! neither calls the planner, optimizer, runtime, or the other interpreter.
//! Inputs are already decoded/validated: schema defaults, RFC3339 parsing and
//! trace admission are outside this oracle. Timestamps are exact nanoseconds.
//! Every decision starts fresh policy-local lazy binding caches. The cache
//! snapshots include only demanded bindings, including failed evaluations.

#[cfg(test)]
mod ir;
#[cfg(test)]
mod plan;
pub(crate) mod value;

#[cfg(test)]
pub(crate) use ir::{evaluate_ir, evaluate_ir_binding};
#[cfg(test)]
pub(crate) use plan::{evaluate_plan, evaluate_plan_binding, evaluate_plan_with_metrics};
pub(crate) use value::{Exact, Value};

use crate::policy_ir::DecisionIr;
use num_bigint::BigInt;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EventStatus {
    Proposed,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Event {
    pub tool: String,
    pub status: EventStatus,
    pub step: u64,
    pub timestamp: BigInt,
    pub tool_call_id: String,
    /// Event fields (args, result, error, metadata, etc.). Core fields and
    /// metadata.timestamp are overwritten by the typed fields above.
    pub payload: BTreeMap<String, Value>,
}

impl Event {
    pub fn value(&self) -> Value {
        let mut fields = self.payload.clone();
        fields.insert("tool".into(), Value::String(self.tool.clone()));
        fields.insert("step".into(), Value::number(self.step));
        fields.insert(
            "tool_call_id".into(),
            Value::String(self.tool_call_id.clone()),
        );
        fields.insert(
            "status".into(),
            Value::String(
                match self.status {
                    EventStatus::Proposed => "proposed",
                    EventStatus::Completed => "completed",
                    EventStatus::Failed => "failed",
                }
                .into(),
            ),
        );
        let mut metadata = match fields.remove("metadata") {
            Some(Value::Record(fields)) => fields,
            _ => BTreeMap::new(),
        };
        metadata.insert("timestamp".into(), Value::Timestamp(self.timestamp.clone()));
        fields.insert("metadata".into(), Value::Record(metadata));
        Value::Record(fields)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Input {
    pub event: Event,
    pub history: Vec<Event>,
    pub environment: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fault {
    Missing,
    Error(String),
}

pub(crate) type EvalResult<T> = Result<T, Fault>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    NotApplicable,
    Pass,
    Fail,
    Missing,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PolicyEvaluation {
    pub policy_id: String,
    pub outcome: Outcome,
    pub decision: Option<DecisionIr>,
    pub fault: Option<Fault>,
    pub binding_values: BTreeMap<String, EvalResult<Value>>,
    /// Bindings only ever asked `EXISTS`; their values were never computed.
    pub binding_presence: BTreeMap<String, EvalResult<bool>>,
    pub binding_evaluations: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Evaluation {
    /// Source order, including policies which are not applicable.
    pub policies: Vec<PolicyEvaluation>,
    pub decision: DecisionIr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BindingEvaluation {
    pub value: EvalResult<Value>,
    pub binding_values: BTreeMap<String, EvalResult<Value>>,
    pub binding_presence: BTreeMap<String, EvalResult<bool>>,
    pub binding_evaluations: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TopKMetrics {
    pub rows_examined: usize,
    pub key_evaluations: usize,
    pub peak_retained_rows: usize,
}

/// Separate from semantic results so instrumentation cannot affect oracle
/// equality. Keys are (policy ID, plan node ID).
pub(crate) type PlanMetrics = BTreeMap<(String, u32), TopKMetrics>;

fn error(message: &str) -> Fault {
    Fault::Error(message.into())
}

fn severity(decision: DecisionIr) -> u8 {
    match decision {
        DecisionIr::Allow => 0,
        DecisionIr::Warn => 1,
        DecisionIr::RequireHumanApproval => 2,
        DecisionIr::Block => 3,
    }
}

#[cfg(test)]
mod tests;
