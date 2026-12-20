use crate::logical_plan::ir::{AggregateIr, HistoricalStatusIr};
use num_bigint::BigInt;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct NodeId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum Shape {
    Rows(usize),
    Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) enum Demand {
    Presence,
    Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum Effect {
    Total,
    MayFault,
}

/// Names a function supplied by the compiler adapter, not arbitrary runtime
/// user code. Declared totality and context independence are obligations, not
/// properties this standalone algebra can prove from an opaque identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Function {
    pub name: String,
    pub input_width: usize,
    pub output: FunctionOutput,
    pub effect: Effect,
    pub context_dependent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum FunctionOutput {
    Predicate,
    Tuple(usize),
    /// Numeric aggregate argument. The reduction checks absence/type only
    /// after evaluating all member expressions, preserving SenSys fault order.
    Number,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Reduction {
    pub function: AggregateIr,
    pub argument: Option<Function>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum Mode {
    Array,
    Scalar,
    OptionalSingle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum Scope {
    Before,
    WithinSteps(u64),
    WithinTime(#[serde(serialize_with = "serialize_integer")] BigInt),
}

fn serialize_integer<S: serde::Serializer>(
    value: &BigInt,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum Operator {
    Scan {
        stream: String,
        status: HistoricalStatusIr,
        width: usize,
    },
    BindingRef {
        input: NodeId,
    },
    TemporalFilter {
        input: NodeId,
        step_column: usize,
        time_column: usize,
        scope: Scope,
    },
    /// Compiler-supplied ordered scope evaluation across all aliases. Unlike
    /// flat temporal columns, paths are read only at their semantic demand point.
    ScopedFilter {
        input: NodeId,
        predicate: Function,
    },
    Filter {
        input: NodeId,
        predicate: Function,
    },
    Join {
        left: NodeId,
        right: NodeId,
        predicate: Function,
    },
    Aggregate {
        input: NodeId,
        keys: Function,
        reductions: Vec<Reduction>,
    },
    Sort {
        input: NodeId,
        keys: Function,
        descending: Vec<bool>,
    },
    Limit {
        input: NodeId,
        count: u64,
    },
    TopK {
        input: NodeId,
        keys: Function,
        descending: Vec<bool>,
        count: u64,
    },
    Project {
        input: NodeId,
        projection: Function,
    },
    Distinct {
        input: NodeId,
    },
    Materialize {
        input: NodeId,
        mode: Mode,
    },
}

impl Operator {
    pub fn inputs(&self) -> Vec<NodeId> {
        match self {
            Self::Scan { .. } => vec![],
            Self::Join { left, right, .. } => vec![*left, *right],
            Self::BindingRef { input }
            | Self::TemporalFilter { input, .. }
            | Self::ScopedFilter { input, .. }
            | Self::Filter { input, .. }
            | Self::Aggregate { input, .. }
            | Self::Sort { input, .. }
            | Self::Limit { input, .. }
            | Self::TopK { input, .. }
            | Self::Project { input, .. }
            | Self::Distinct { input }
            | Self::Materialize { input, .. } => vec![*input],
        }
    }

    pub fn functions(&self) -> Vec<&Function> {
        match self {
            Self::Filter { predicate, .. }
            | Self::ScopedFilter { predicate, .. }
            | Self::Join { predicate, .. } => vec![predicate],
            Self::Project { projection, .. } => vec![projection],
            Self::Sort { keys, .. } | Self::TopK { keys, .. } => vec![keys],
            Self::Aggregate {
                keys, reductions, ..
            } => std::iter::once(keys)
                .chain(reductions.iter().filter_map(|r| r.argument.as_ref()))
                .collect(),
            _ => vec![],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Graph {
    /// Topological arena. Inputs must point backward, including binding reads.
    pub nodes: Vec<Operator>,
    pub roots: Vec<NodeId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) enum Version {
    Old,
    Delta,
    New,
}

/// Relational difference equation. `Apply` means the owning operator applied to
/// its argument relations. It is only admitted for total, context-fixed nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum Equation {
    Input { port: usize, version: Version },
    Apply(Vec<Equation>),
    Add(Vec<Equation>),
    Negate(Box<Equation>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum Recipe {
    SourceDelta,
    Equation(Equation),
    /// Recompute affected groups, replacing old output rows. COUNT/SUM additionally
    /// have exact count/weighted-sum update laws; MIN/MAX need member state.
    GroupReplacement {
        updates: Vec<AggregateUpdate>,
    },
    /// Count threshold plus earliest surviving representative/order replacement.
    DistinctReplacement,
    /// Full ordered snapshot difference: correct specification, not optimized TopK.
    OrderedReplacement,
    /// Predicate membership is evaluated with each snapshot's own context.
    ScopedReplacement,
    /// Never expose computation faults during append; enter only under demand.
    Deferred,
    /// Conversion/replacement, NOT arithmetic subtraction of scalar values/faults.
    ValueReplacement,
    BindingRead,
}

/// Accumulator laws apply independently within each affected key. Result rows
/// are replaced separately; adding a SUM contribution is not inserting that
/// contribution as the new aggregate result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum AggregateUpdate {
    /// count_new = count_old + sum(delta_weight).
    CountDelta,
    /// sum_new = sum_old + sum(argument(row) * delta_weight(row)).
    SumDelta,
    /// min/max_new = extrema(new_members); retain members for retractions.
    RecomputeExtremum,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum StateNeed {
    None,
    SourceRows,
    BothInputRelations,
    GroupCountsAndSums,
    GroupMembers,
    MultiplicitiesAndRepresentatives,
    OrderedMembers,
    ScopedMembers,
    DeferredInputs,
    DemandCaches,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum PresenceRule {
    EvaluateRows,
    Input,
    InputUnlessZero,
    EvaluateValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Formula {
    pub shape: Shape,
    pub recipe: Recipe,
    pub state: StateNeed,
    pub presence: PresenceRule,
    /// Transitive dependencies, used to prohibit treating dynamic input as fixed.
    pub context_dependent: bool,
    pub may_fault: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Program {
    pub source: Graph,
    pub formulas: Vec<Formula>,
}
