use crate::span::SourceSpan;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(pub u32);

#[derive(Debug, Clone, PartialEq)]
pub struct ProgramAst {
    pub tools: Vec<ToolDeclAst>,
    pub env: Option<EnvDeclAst>,
    pub agents: Option<AgentsDeclAst>,
    pub runtime: Option<RuntimeDeclAst>,
    pub policies: Vec<PolicyAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolDeclAst {
    pub name: String,
    pub args: Vec<FieldDeclAst>,
    pub result: Vec<FieldDeclAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnvDeclAst {
    pub fields: Vec<FieldDeclAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentsDeclAst {
    pub agent_ids: Vec<String>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDeclAst {
    pub name: String,
    pub ty: TypeAst,
    pub optional: bool,
    pub default: Option<ExprAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeAst {
    String(SourceSpan),
    Number(SourceSpan),
    Boolean(SourceSpan),
    Timestamp(SourceSpan),
    Duration(SourceSpan),
    Null(SourceSpan),
    Any(SourceSpan),
    Array(Box<TypeAst>, SourceSpan),
    Object(Vec<FieldDeclAst>, SourceSpan),
}

impl TypeAst {
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::String(s)
            | Self::Number(s)
            | Self::Boolean(s)
            | Self::Timestamp(s)
            | Self::Duration(s)
            | Self::Null(s)
            | Self::Any(s)
            | Self::Array(_, s)
            | Self::Object(_, s) => *s,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeDeclAst {
    pub unmatched_tool: EffectAst,
    pub malformed_event: EffectAst,
    pub missing_value: EffectAst,
    pub evaluation_error: EffectAst,
    /// `MAX_LATENESS: <duration>`: how far behind the newest admitted
    /// timestamp an event or proposal may be. Absent means unbounded.
    pub max_lateness: Option<String>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectAst {
    Allow,
    Warn,
    RequireHumanApproval,
    Block,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PolicyAst {
    pub id: String,
    pub description: Option<String>,
    pub trigger: TriggerAst,
    pub bindings: Vec<BindingAst>,
    pub requirements: Vec<ExprAst>,
    pub effects: EffectsAst,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TriggerAst {
    pub tool: String,
    pub filters: Vec<ExprAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BindingAst {
    pub name: String,
    pub query: QueryAst,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectsAst {
    pub on_pass: EffectAst,
    pub on_fail: EffectAst,
    pub on_missing: Option<EffectAst>,
    pub on_error: Option<EffectAst>,
    /// The `ON PASS <decision>` clause.
    pub on_pass_span: SourceSpan,
    /// The `ON FAIL <decision>` clause.
    pub on_fail_span: SourceSpan,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryAst {
    pub select: SelectAst,
    pub from: RelationAst,
    pub joins: Vec<JoinAst>,
    pub filters: Vec<ExprAst>,
    pub temporal: Option<TemporalScopeAst>,
    pub group_by: Vec<ExprAst>,
    pub having: Option<ExprAst>,
    pub order_by: Vec<OrderKeyAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectAst {
    pub mode: SelectModeAst,
    pub value: ExprAst,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectModeAst {
    Scalar,
    Latest,
    First,
    All,
    Distinct,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RelationAst {
    pub source: RelationSourceAst,
    pub alias: String,
    pub temporal: Option<TemporalScopeAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RelationSourceAst {
    ToolStream {
        tool: String,
        status: HistoricalStatusAst,
    },
    Binding {
        name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoricalStatusAst {
    Completed,
    Failed,
    Proposed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JoinAst {
    pub relation: RelationAst,
    pub on: ExprAst,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TemporalScopeAst {
    Before { anchor: ExprAst, span: SourceSpan },
    WithinSteps { steps: u64, span: SourceSpan },
    WithinDuration { literal: String, span: SourceSpan },
}

impl TemporalScopeAst {
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::Before { span, .. }
            | Self::WithinSteps { span, .. }
            | Self::WithinDuration { span, .. } => *span,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderKeyAst {
    pub expr: ExprAst,
    pub direction: OrderDirectionAst,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderDirectionAst {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExprAst {
    pub id: NodeId,
    pub kind: ExprKindAst,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKindAst {
    Literal(LiteralAst),
    Path(Vec<String>),
    Array(Vec<ExprAst>),
    Record(Vec<(String, ExprAst)>),
    Unary {
        op: UnaryOpAst,
        expr: Box<ExprAst>,
    },
    Binary {
        op: BinaryOpAst,
        left: Box<ExprAst>,
        right: Box<ExprAst>,
    },
    Aggregate {
        function: AggregateAst,
        argument: Option<Box<ExprAst>>,
    },
    CollectionQuantifier {
        quantifier: CollectionQuantifierAst,
        variable: String,
        collection: Box<ExprAst>,
        predicate: Box<ExprAst>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum LiteralAst {
    String(String),
    Number(String),
    Percentage(String),
    Duration(String),
    Boolean(bool),
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOpAst {
    Not,
    Negate,
    Positive,
    Exists,
    NotExists,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOpAst {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateAst {
    Count,
    Sum,
    Min,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionQuantifierAst {
    All,
    Any,
    None,
}
