use serde::{Deserialize, Serialize};

/// PolicyIR version produced by lowering and required by the planner.
pub const POLICY_IR_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactNumberIr {
    pub numerator: String,
    pub denominator: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledPolicyProgramIr {
    pub ir_version: u32,
    pub tool_registry: Vec<ToolSchemaIr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<EnvironmentSchemaIr>,
    pub agents: Vec<String>,
    pub runtime: RuntimeDefaultsIr,
    pub bundle: PolicyBundleIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSchemaIr {
    pub name: String,
    pub args: Vec<FieldSchemaIr>,
    pub result: Vec<FieldSchemaIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentSchemaIr {
    pub fields: Vec<FieldSchemaIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldSchemaIr {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: TypeIr,
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ExprIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TypeIr {
    String,
    Number,
    Boolean,
    Timestamp,
    Duration,
    Null,
    Any,
    Optional { inner: Box<TypeIr> },
    Array { items: Box<TypeIr> },
    Object { fields: Vec<FieldSchemaIr> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeDefaultsIr {
    pub unmatched_tool: DecisionIr,
    pub malformed_event: DecisionIr,
    pub missing_value: DecisionIr,
    pub evaluation_error: DecisionIr,
    /// Allowed lateness in nanoseconds: an event or proposal whose timestamp
    /// is more than this behind the newest admitted timestamp is malformed.
    /// `None` is unbounded. Omitted from the artifact when `None`, so bundles
    /// without it keep their hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lateness: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionIr {
    Allow,
    Warn,
    RequireHumanApproval,
    Block,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyBundleIr {
    pub policy_bundle_id: String,
    pub version: String,
    pub environment_id: String,
    pub policies: Vec<PolicyRuleIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyRuleIr {
    pub policy_id: String,
    pub description: String,
    pub trigger: TriggerIr,
    pub bindings: Vec<BindingIr>,
    pub requirements: Vec<ExprIr>,
    pub effects: EffectsIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerIr {
    pub tool: String,
    pub filters: Vec<ExprIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BindingIr {
    pub name: String,
    pub query: QueryIr,
    pub result_type: TypeIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectsIr {
    pub on_pass: DecisionIr,
    pub on_fail: DecisionIr,
    pub on_missing: DecisionIr,
    pub on_error: DecisionIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryIr {
    pub select: SelectIr,
    pub from: RelationIr,
    pub joins: Vec<JoinIr>,
    pub filters: Vec<ExprIr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporal: Option<TemporalScopeIr>,
    pub group_by: Vec<ExprIr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub having: Option<ExprIr>,
    pub order_by: Vec<OrderKeyIr>,
    pub stable_tie_breakers: Vec<StableOrderKeyIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectIr {
    pub mode: SelectModeIr,
    pub value: ExprIr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectModeIr {
    Scalar,
    Latest,
    First,
    All,
    Distinct,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationIr {
    pub source: RelationSourceIr,
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporal: Option<TemporalScopeIr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelationSourceIr {
    ToolStream {
        tool: String,
        status: HistoricalStatusIr,
    },
    Binding {
        name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoricalStatusIr {
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinIr {
    pub relation: RelationIr,
    pub on: ExprIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TemporalScopeIr {
    Before { anchor: ExprIr },
    WithinSteps { steps: u64 },
    WithinDuration { nanoseconds: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderKeyIr {
    pub expr: ExprIr,
    pub direction: OrderDirectionIr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderDirectionIr {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StableOrderKeyIr {
    pub alias: String,
    pub key: StableKeyIr,
    pub direction: OrderDirectionIr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StableKeyIr {
    Step,
    ToolCallId,
    BindingPosition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExprIr {
    Literal {
        value: LiteralIr,
    },
    Path {
        root: PathRootIr,
        segments: Vec<String>,
    },
    Array {
        items: Vec<ExprIr>,
    },
    Record {
        fields: Vec<RecordFieldIr>,
    },
    Unary {
        op: UnaryOpIr,
        expr: Box<ExprIr>,
    },
    Binary {
        op: BinaryOpIr,
        left: Box<ExprIr>,
        right: Box<ExprIr>,
    },
    Aggregate {
        function: AggregateIr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        argument: Option<Box<ExprIr>>,
    },
    CollectionQuantifier {
        quantifier: CollectionQuantifierIr,
        variable: String,
        collection: Box<ExprIr>,
        predicate: Box<ExprIr>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum LiteralIr {
    String(String),
    Number(ExactNumberIr),
    Duration { nanoseconds: String },
    Boolean(bool),
    Null,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum PathRootIr {
    Event,
    Environment,
    Alias(String),
    Binding(String),
    Variable(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordFieldIr {
    pub name: String,
    pub value: ExprIr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnaryOpIr {
    Not,
    Negate,
    Positive,
    Exists,
    NotExists,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BinaryOpIr {
    Add,
    Subtract,
    Multiply,
    Divide,
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
    And,
    Or,
    In,
    NotIn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggregateIr {
    Count,
    Sum,
    Min,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionQuantifierIr {
    All,
    Any,
    None,
}
