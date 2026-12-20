use crate::logical_plan::ir::*;
use crate::optimizer::analysis::{ConsumerDemand, EvaluationObligations};
use crate::core_ir::ir::{TypeIr};
use crate::logical_plan::ir::{HistoricalStatusIr};
use serde::Serialize;

pub(crate) const PHYSICAL_PLAN_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PhysicalProgramPlan {
    pub version: u32,
    /// Immutable semantic contract: catalog, applicability, bindings, expressions,
    /// effects and source-node provenance. Not a new canonical PolicyIR artifact.
    pub source: LogicalProgramPlan,
    pub incremental: crate::incremental_plan::ir::IncrementalDataflowPlan,
    pub contract: ExecutionContract,
    /// Access-selection provenance used by validation. `dataflow` is the final
    /// executable graph; baseline labels here are not a second execution path.
    #[serde(skip)]
    pub policies: Vec<PhysicalPolicyPlan>,
    pub states: Vec<StateDeclaration>,
    pub append: Vec<AppendRoute>,
    pub dataflow: Vec<super::dataflow::FlowPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExecutionContract {
    /// The future executor must admit schema-valid completed/failed events with
    /// unique IDs and strictly increasing steps, isolated by run and bundle.
    pub admitted_append_only_history: bool,
    /// Maintained summaries describe the full current prefix, not past snapshots.
    /// A proposed step must exceed every appended step. Repeated reads are allowed.
    pub decisions_use_latest_history: bool,
    pub exact_rational_numbers_and_nanosecond_time: bool,
    pub independent_presence_and_value_caches: bool,
    /// Append updates and decisions must see one consistent state version.
    pub atomic_append_and_consistent_reads: bool,
    /// Planner state is decision state, not a replacement for an audit log.
    pub audit_history_is_separate: bool,
}

impl Default for ExecutionContract {
    fn default() -> Self {
        Self {
            admitted_append_only_history: true,
            decisions_use_latest_history: true,
            exact_rational_numbers_and_nanosecond_time: true,
            independent_presence_and_value_caches: true,
            atomic_append_and_consistent_reads: true,
            audit_history_is_separate: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PhysicalPolicyPlan {
    pub policy_id: String,
    /// Source binding IDs remain stable. Roots are entered lazily, not eagerly.
    pub roots: Vec<(BindingPlanId, PlanNodeId)>,
    /// Only nodes reachable through physical inputs or expression bindings remain.
    /// Source node IDs are preserved, so this vector may be sparse.
    pub nodes: Vec<PhysicalNode>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PhysicalNode {
    pub id: PlanNodeId,
    pub semantic: LogicalOperator,
    pub inputs: Vec<PlanNodeId>,
    pub algorithm: Algorithm,
    pub demand: ConsumerDemand,
    pub evaluation: EvaluationObligations,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub(crate) struct StateId(pub u32);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Algorithm {
    StreamScan {
        state: StateId,
    },
    BindingRead,
    TemporalCheck,
    PredicateFilter,
    /// Evaluate left then right, including an empty left; emit left-major pairs.
    NestedLoopJoin,
    RecomputeAggregate,
    StableSort,
    Limit,
    /// Evaluate all demanded keys before discarding rows. Existence skips keys.
    BoundedTopK,
    Projection,
    StableDistinct,
    LazyMaterialize,
    /// Probe composite keys, apply scopes, then the original predicate. Buckets
    /// keep append order. Probe expressions and the predicate are proven total.
    HashLookup {
        state: StateId,
        probes: Vec<LogicalExpr>,
        scopes: Vec<LogicalTemporalScope>,
    },
    /// Apply the exact temporal predicate, then restore source append order.
    TemporalRange {
        state: StateId,
        scope: LogicalTemporalScope,
    },
    /// Read left rows in order; probe right buckets in append order, apply right
    /// scopes and the original ON predicate. Duplicate pairs are not collapsed.
    IndexedJoin {
        state: StateId,
        probes: Vec<LogicalExpr>,
        right_scopes: Vec<LogicalTemporalScope>,
    },
    /// Return group/aggregate slots, including global COUNT/SUM empty identities
    /// and missing MIN/MAX. HAVING remains a separate decision operator.
    MaintainedAggregate {
        state: StateId,
        probes: Vec<LogicalExpr>,
    },
    /// At most one matching raw row. Projection still happens at decision time.
    LatestLookup {
        state: StateId,
        probes: Vec<LogicalExpr>,
    },
}

impl Algorithm {
    pub(crate) fn state(&self) -> Option<StateId> {
        match self {
            Self::StreamScan { state }
            | Self::HashLookup { state, .. }
            | Self::TemporalRange { state, .. }
            | Self::IndexedJoin { state, .. }
            | Self::MaintainedAggregate { state, .. }
            | Self::LatestLookup { state, .. } => Some(*state),
            _ => None,
        }
    }
    pub(super) fn remap_state(&mut self, id: StateId) {
        match self {
            Self::StreamScan { state }
            | Self::HashLookup { state, .. }
            | Self::TemporalRange { state, .. }
            | Self::IndexedJoin { state, .. }
            | Self::MaintainedAggregate { state, .. }
            | Self::LatestLookup { state, .. } => *state = id,
            _ => unreachable!("only state readers are remapped"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct TypedField {
    pub path: Vec<String>,
    pub ty: TypeIr,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct StateDeclaration {
    pub id: StateId,
    pub policy_index: usize,
    pub source_scan: PlanNodeId,
    pub tool: String,
    pub status: HistoricalStatusIr,
    pub alias: String,
    /// Fields read from appends; None means whole event. Row layouts also retain
    /// this projection plus core identity/order/time. Summaries retain only their
    /// declared accumulators/keys (LatestRows additionally retains its chosen row).
    pub event_fields: Option<Vec<Vec<String>>>,
    /// Total history-only predicates; no environment/proposed-event dependencies.
    pub append_filters: Vec<LogicalExpr>,
    pub layout: StateLayout,
    pub retention: Retention,
    pub consumers: Vec<PlanNodeId>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum StateLayout {
    Rows,
    /// Primitive typed keys; exact numbers use canonical rational equality.
    HashRows {
        keys: Vec<TypedField>,
    },
    OrderedRows {
        key: TypedField,
    },
    /// Each partition stores its latest row by step (unique admitted steps).
    LatestRows {
        partition: Vec<TypedField>,
    },
    /// Each partition/group stores a row count plus these accumulators. Count
    /// distinguishes absent groups and supplies exact empty-result semantics.
    /// Group output follows ascending exact group keys, as in logical aggregation.
    Aggregates {
        partition: Vec<TypedField>,
        groups: Vec<LogicalGroupKey>,
        accumulators: Vec<LogicalAggregate>,
    },
    /// Like `Aggregates`, over one sliding window relative to the decision
    /// (`WITHIN n STEPS` or `WITHIN duration`). Each partition/group keeps the
    /// in-window rows' (step, time, arguments) so expiry retracts exactly; the
    /// read expires rows against the decision context first. Sound under the
    /// admission contract (steps strictly increase, time never decreases).
    WindowedAggregates {
        partition: Vec<TypedField>,
        groups: Vec<LogicalGroupKey>,
        accumulators: Vec<LogicalAggregate>,
        scope: LogicalTemporalScope,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Retention {
    /// Only emit the admitted batch; all consumers maintain sufficient state.
    TransientInput,
    /// No destructive time expiration: some consumer reads unbounded history.
    AllRows,
    /// Every consumer reads a bounded window, so rows beyond every bound are
    /// expired at append time. Bounds are the widest among the consumers:
    /// a row is kept while `step >= tip + 1 - steps` or
    /// `time >= tip_time - nanoseconds` (whichever bounds are present). Sound
    /// because admitted steps strictly increase and timestamps never decrease,
    /// so no later decision can reach an expired row.
    Window {
        steps: Option<u64>,
        nanoseconds: Option<u128>,
    },
    /// Keep the sufficient summary; do not retain raw events in this state.
    SummaryPerKey,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct AppendRoute {
    pub tool: String,
    pub status: HistoricalStatusIr,
    pub updates: Vec<AppendUpdate>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct AppendUpdate {
    pub state: StateId,
    /// Source mapping, filters and key expressions are in the target declaration.
    pub action: AppendAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AppendAction {
    StoreRow,
    InsertHashRow,
    InsertOrderedRow,
    ReplaceLatestRow,
    AccumulateCountSumMinMax,
    /// Accumulate, then expire rows beyond the window relative to this event.
    AccumulateWindowed,
}
