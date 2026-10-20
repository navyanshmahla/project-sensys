use crate::incremental_algebra::ir as algebra;
use crate::logical_plan::ir::*;
use crate::optimizer::analysis::{ConsumerDemand, EvaluationObligations, ExpressionProperties};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct IncrementalDataflowPlan {
    pub version: u32,
    /// Retains the catalog and policy control flow, not a second executable path.
    pub source: LogicalProgramPlan,
    pub policies: Vec<IncrementalPolicyPlan>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct IncrementalPolicyPlan {
    pub policy_id: String,
    pub program: algebra::Program,
    pub functions: BTreeMap<String, ExpressionFunction>,
    pub bindings: Vec<BindingRoot>,
    pub nodes: Vec<NodeMapping>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct BindingRoot {
    pub binding: BindingPlanId,
    pub name: String,
    pub root: algebra::NodeId,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct NodeMapping {
    pub logical: PlanNodeId,
    pub incremental: algebra::NodeId,
    pub layout: RowLayout,
    pub input_class: InputClass,
    pub demand: ConsumerDemand,
    pub evaluation: EvaluationObligations,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum InputClass {
    Constant,
    HistoryOnly,
    DecisionOnly,
    HistoryAndDecision,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct RowLayout {
    pub columns: Vec<Column>,
    /// Stable binding position is carried in row identity, not user payload.
    pub identity_width: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum Column {
    Alias {
        name: String,
        source: PlanNodeId,
        identity: usize,
        raw: bool,
    },
    Group {
        slot: GroupSlotId,
    },
    Aggregate {
        slot: AggregateSlotId,
    },
    Projected,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ExpressionFunction {
    pub contract: algebra::Function,
    pub layout: RowLayout,
    pub body: FunctionBody,
    pub properties: ExpressionProperties,
    /// Lazy reads only: these must never become eager relational input edges.
    pub bindings: Vec<BindingRoot>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) enum FunctionBody {
    Expressions(Vec<LogicalExpr>),
    /// Each key is required before evaluating the next key.
    GroupKeys(Vec<LogicalExpr>),
    SortKeys(Vec<LogicalSortKey>),
    Scope(LogicalTemporalScope),
    ScanProjection {
        required_fields: Vec<Vec<String>>,
    },
}
