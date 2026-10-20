use crate::policy_ir::{
    AggregateIr, BinaryOpIr, CollectionQuantifierIr, DecisionIr, EnvironmentSchemaIr,
    HistoricalStatusIr, LiteralIr, OrderDirectionIr, PathRootIr, RuntimeDefaultsIr, StableKeyIr,
    ToolSchemaIr, TypeIr, UnaryOpIr,
};
use serde::Serialize;

pub(crate) const LOGICAL_PLAN_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalProgramPlan {
    pub plan_version: u32,
    pub source_ir_version: u32,
    pub catalog: LogicalCatalog,
    pub runtime: RuntimeDefaultsIr,
    pub bundle: LogicalBundlePlan,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalCatalog {
    pub tools: Vec<ToolSchemaIr>,
    pub environment: Option<EnvironmentSchemaIr>,
    pub agents: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalBundlePlan {
    pub policy_bundle_id: String,
    pub version: String,
    pub environment_id: String,
    pub policies: Vec<LogicalPolicyPlan>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalPolicyPlan {
    pub policy_id: String,
    pub description: String,
    pub trigger: TriggerPlan,
    pub bindings: Vec<LogicalBindingPlan>,
    pub requirements: Vec<RequirementPlan>,
    pub effects: LogicalEffects,
    pub nodes: Vec<PlanNode>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct TriggerPlan {
    pub tool: String,
    pub filters: Vec<LogicalExpr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub(crate) struct BindingPlanId(pub u32);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalBindingPlan {
    pub id: BindingPlanId,
    pub name: String,
    pub root: PlanNodeId,
    pub result_type: TypeIr,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct RequirementPlan {
    pub ordinal: u32,
    pub expression: LogicalExpr,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalEffects {
    pub on_pass: DecisionIr,
    pub on_fail: DecisionIr,
    pub on_missing: DecisionIr,
    pub on_error: DecisionIr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub(crate) struct PlanNodeId(pub u32);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PlanNode {
    pub id: PlanNodeId,
    pub operator: LogicalOperator,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "operator", rename_all = "snake_case")]
pub(crate) enum LogicalOperator {
    Scan {
        tool: String,
        status: HistoricalStatusIr,
        alias: String,
        /// None retains the whole event; Some retains only these paths.
        required_fields: Option<Vec<Vec<String>>>,
    },
    BindingRef {
        binding: BindingPlanId,
        binding_name: String,
        binding_root: PlanNodeId,
        alias: String,
    },
    TemporalFilter {
        input: PlanNodeId,
        scope: LogicalTemporalScope,
    },
    Filter {
        input: PlanNodeId,
        phase: FilterPhase,
        predicate: LogicalExpr,
    },
    Join {
        left: PlanNodeId,
        right: PlanNodeId,
        predicate: LogicalExpr,
    },
    Aggregate {
        input: PlanNodeId,
        group_keys: Vec<LogicalGroupKey>,
        aggregates: Vec<LogicalAggregate>,
    },
    Sort {
        input: PlanNodeId,
        keys: Vec<LogicalSortKey>,
    },
    Limit {
        input: PlanNodeId,
        count: u64,
    },
    /// Evaluate all keys, then retain the first K rows in deterministic order.
    TopK {
        input: PlanNodeId,
        keys: Vec<LogicalSortKey>,
        count: u64,
    },
    Project {
        input: PlanNodeId,
        expression: LogicalExpr,
    },
    Distinct {
        input: PlanNodeId,
    },
    Materialize {
        input: PlanNodeId,
        mode: MaterializeMode,
        result_type: TypeIr,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FilterPhase {
    Where,
    Having,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum LogicalTemporalScope {
    Before { anchor: LogicalExpr },
    WithinSteps { steps: u64 },
    WithinDuration { nanoseconds: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MaterializeMode {
    Scalar,
    OptionalSingle,
    Array,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub(crate) struct GroupSlotId(pub u32);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalGroupKey {
    pub slot: GroupSlotId,
    pub expression: LogicalExpr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub(crate) struct AggregateSlotId(pub u32);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalAggregate {
    pub slot: AggregateSlotId,
    pub function: AggregateIr,
    pub argument: Option<LogicalExpr>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalSortKey {
    pub key: LogicalSortKeyKind,
    pub direction: OrderDirectionIr,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum LogicalSortKeyKind {
    Expression { expression: LogicalExpr },
    Stable { alias: String, key: StableKeyIr },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum LogicalExpr {
    Literal {
        value: LiteralIr,
    },
    Path {
        root: PathRootIr,
        segments: Vec<String>,
    },
    Array {
        items: Vec<LogicalExpr>,
    },
    Record {
        fields: Vec<LogicalRecordField>,
    },
    Unary {
        op: UnaryOpIr,
        expression: Box<LogicalExpr>,
    },
    Binary {
        op: BinaryOpIr,
        left: Box<LogicalExpr>,
        right: Box<LogicalExpr>,
    },
    GroupSlot {
        slot: GroupSlotId,
    },
    AggregateSlot {
        slot: AggregateSlotId,
    },
    CollectionQuantifier {
        quantifier: CollectionQuantifierIr,
        variable: String,
        collection: Box<LogicalExpr>,
        predicate: Box<LogicalExpr>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct LogicalRecordField {
    pub name: String,
    pub value: LogicalExpr,
}
