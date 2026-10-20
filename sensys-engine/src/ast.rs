use crate::syntax::{SourceEffect, SourcePredicateOp, SourceQuantifier, SourceStatus};
use crate::value::JsonValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceSpan {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub column: usize,
}

impl SourceSpan {
    pub const fn new(start: usize, end: usize, line: usize, column: usize) -> Self {
        Self {
            start,
            end,
            line,
            column,
        }
    }

    pub const fn synthetic() -> Self {
        Self::new(0, 0, 0, 0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SenSysFileAst {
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
pub struct RuntimeDeclAst {
    pub unmatched_tool: RuntimeDecisionAst,
    pub malformed_event: RuntimeDecisionAst,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeDecisionAst {
    Allow,
    Block,
    Warn,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDeclAst {
    pub name: String,
    pub ty: TypeAst,
    pub optional: bool,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeAst {
    String {
        span: SourceSpan,
    },
    Number {
        span: SourceSpan,
    },
    Boolean {
        span: SourceSpan,
    },
    Null {
        span: SourceSpan,
    },
    Any {
        span: SourceSpan,
    },
    Array {
        items: Box<TypeAst>,
        span: SourceSpan,
    },
    Object {
        fields: Vec<FieldDeclAst>,
        span: SourceSpan,
    },
}

impl TypeAst {
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::String { span }
            | Self::Number { span }
            | Self::Boolean { span }
            | Self::Null { span }
            | Self::Any { span }
            | Self::Array { span, .. }
            | Self::Object { span, .. } => *span,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PolicyAst {
    pub id: String,
    pub description: Option<DescriptionAst>,
    pub when: WhenAst,
    pub requirements: Vec<RequirementAst>,
    pub effects: EffectsAst,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DescriptionAst {
    pub value: String,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhenAst {
    pub tool: String,
    pub status: SourceStatus,
    pub where_clauses: Vec<PredicateAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RequirementAst {
    pub id: Option<String>,
    pub quantifier: SourceQuantifier,
    pub scope: ScopeAst,
    pub agents: Option<Vec<String>>,
    pub match_: MatchAst,
    pub where_clauses: Vec<PredicateAst>,
    pub count_compare: Option<CountCompareAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScopeAst {
    Before {
        anchor: String,
        span: SourceSpan,
    },
    WithinSteps {
        window: u64,
        anchor: String,
        span: SourceSpan,
    },
    WithinTime {
        window: String,
        anchor: String,
        span: SourceSpan,
    },
}

impl ScopeAst {
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::Before { span, .. }
            | Self::WithinSteps { span, .. }
            | Self::WithinTime { span, .. } => *span,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchAst {
    pub tool: String,
    pub status: SourceStatus,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PredicateAst {
    pub left: OperandAst,
    pub op: SourcePredicateOp,
    pub right: Option<OperandAst>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OperandAst {
    Path { path: String, span: SourceSpan },
    Const { value: JsonValue, span: SourceSpan },
}

impl OperandAst {
    pub fn path(path: impl Into<String>, span: SourceSpan) -> Self {
        Self::Path {
            path: path.into(),
            span,
        }
    }

    pub fn constant(value: JsonValue, span: SourceSpan) -> Self {
        Self::Const { value, span }
    }

    pub fn span(&self) -> SourceSpan {
        match self {
            Self::Path { span, .. } | Self::Const { span, .. } => *span,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CountCompareAst {
    pub op: CountCompareAstOp,
    pub right: OperandAst,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountCompareAstOp {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectsAst {
    pub on_pass: SourceEffect,
    pub on_fail: SourceEffect,
    pub span: SourceSpan,
}
