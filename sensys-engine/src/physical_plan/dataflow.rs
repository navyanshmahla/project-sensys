//! Concrete update/read graph. Access paths are guarded connected-subgraph
//! implementations; general operators consume changes from other operators.
use super::{
    eligibility,
    ir::*,
    planner::{PhysicalPlanningError, PlanningMode},
};
use crate::incremental_algebra::ir as a;
use crate::incremental_plan::ir::{Column, FunctionBody, IncrementalPolicyPlan};
use crate::logical_plan::ir::*;
use crate::core_ir::ir::{BinaryOpIr, TypeIr};
use crate::logical_plan::ir::{PathRootIr};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct OpId(pub usize);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct FlowPolicy {
    pub policy_id: String,
    pub nodes: Vec<FlowNode>,
    pub bindings: Vec<(BindingPlanId, OpId)>,
    /// Execute in order against an immutable pre-batch snapshot. Publish only
    /// after all updates complete; decisions cannot see partially updated state.
    pub append_order: Vec<OpId>,
    pub edges: Vec<UpdateEdge>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct FlowNode {
    pub id: OpId,
    pub incremental: a::NodeId,
    pub logical: Option<PlanNodeId>,
    pub inputs: Vec<OpId>,
    pub lazy_bindings: Vec<OpId>,
    pub algorithm: FlowAlgorithm,
    pub maintained: bool,
    /// Cache this output only when a lazy consumer needs a snapshot. Otherwise
    /// forward deltas and retain only the algorithm's own required state.
    pub retain_output: bool,
    pub state: Option<FlowState>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct UpdateEdge {
    pub from: OpId,
    pub to: OpId,
    pub port: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum FlowAlgorithm {
    Access {
        logical: PlanNodeId,
        implementation: Algorithm,
    },
    DeltaFilter,
    DeltaProject,
    /// Three terms use old snapshots, including exactly one delta/delta term.
    DeltaJoin {
        keys: Vec<(ColumnKey, ColumnKey)>,
    },
    KeyedAggregate,
    CountedDistinct,
    OrderedSelection,
    /// Execute the original operator only when demanded, preserving error order.
    Deferred,
    BindingRead,
    Materialize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ColumnKey {
    pub column: usize,
    pub path: Vec<String>,
    pub ty: TypeIr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum FlowState {
    /// Output collection supports lazy consumers and shared downstream reads.
    OutputRows,
    /// Hash buckets contain ordered weighted rows on each input; no set semantics.
    JoinInputs,
    /// Count and exact sum, plus ordered value multiplicities for extrema.
    GroupAccumulators,
    /// Values map to occurrence counts and ordered surviving representatives.
    DistinctRepresentatives,
    OrderedMembers,
}

pub(super) fn build(
    plan: &PhysicalProgramPlan,
    mode: PlanningMode,
) -> Result<Vec<FlowPolicy>, PhysicalPlanningError> {
    let mut result = Vec::with_capacity(plan.incremental.policies.len());
    for (pi, inc) in plan.incremental.policies.iter().enumerate() {
        let logical = &plan.source.bundle.policies[pi];
        let access = plan.policies[pi]
            .nodes
            .iter()
            .filter(|n| n.algorithm.state().is_some())
            .map(|n| {
                (
                    inc.nodes
                        .iter()
                        .find(|m| m.logical == n.id)
                        .unwrap()
                        .incremental,
                    n,
                )
            })
            .collect::<BTreeMap<_, _>>();
        let mapped = inc
            .nodes
            .iter()
            .map(|m| (m.incremental, m.logical))
            .collect::<BTreeMap<_, _>>();
        let mut needed = BTreeSet::new();
        let mut pending = plan.policies[pi]
            .roots
            .iter()
            .map(|(_, id)| inc.nodes[id.0 as usize].incremental)
            .collect::<Vec<_>>();
        while let Some(id) = pending.pop() {
            if !needed.insert(id) {
                continue;
            }
            if let Some(node) = access.get(&id) {
                pending.extend(
                    node.inputs
                        .iter()
                        .map(|i| inc.nodes[i.0 as usize].incremental),
                );
            } else {
                pending.extend(inc.program.source.nodes[id.0].inputs());
            }
            for f in inc.program.source.nodes[id.0].functions() {
                pending.extend(inc.functions[&f.name].bindings.iter().map(|b| b.root));
            }
        }
        let ids = needed
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, OpId(i)))
            .collect::<BTreeMap<_, _>>();
        let mut nodes: Vec<FlowNode> = Vec::new();
        for id in &needed {
            let op = &inc.program.source.nodes[id.0];
            let input_ids = if let Some(n) = access.get(id) {
                n.inputs
                    .iter()
                    .map(|i| inc.nodes[i.0 as usize].incremental)
                    .collect()
            } else {
                op.inputs()
            };
            let inputs = input_ids.iter().map(|i| ids[i]).collect::<Vec<_>>();
            let mut lazy_bindings = op
                .functions()
                .iter()
                .flat_map(|f| inc.functions[&f.name].bindings.iter().map(|b| ids[&b.root]))
                .collect::<Vec<_>>();
            lazy_bindings.sort();
            lazy_bindings.dedup();
            let fixed = op.functions().iter().all(|f| {
                !f.context_dependent
                    && (f.effect == a::Effect::Total
                        || typed_function(&plan.source, logical, inc, *id, f))
            });
            let parents_maintained = inputs.iter().all(|i| nodes[i.0].maintained);
            let enabled =
                mode == PlanningMode::Standard && parents_maintained && lazy_bindings.is_empty();
            let (algorithm, state, maintained, reason) = if let Some(n) = access.get(id) {
                let maintained = matches!(n.algorithm, Algorithm::StreamScan { .. });
                (FlowAlgorithm::Access { logical: n.id, implementation: n.algorithm.clone() }, None, maintained,
                 "Guarded access path: typed total keys/predicates; summaries require latest admitted prefix, and retain original residuals and scopes")
            } else {
                match op {
                    a::Operator::Filter { .. } if enabled && fixed => (FlowAlgorithm::DeltaFilter, Some(FlowState::OutputRows), true, "Fixed total predicate forwards weighted changes"),
                    a::Operator::Project { .. } if enabled && fixed => (FlowAlgorithm::DeltaProject, Some(FlowState::OutputRows), true, "Fixed total projection maps weighted changes"),
                    a::Operator::Join { .. } if enabled && fixed => (FlowAlgorithm::DeltaJoin { keys: join_keys(&plan.source, logical, inc, op) }, Some(FlowState::JoinInputs), true, "Old-input delta join; typed equalities select hash arrangements, otherwise ordered nested comparison"),
                    a::Operator::Aggregate { .. } if enabled && (fixed || typed_aggregate(&plan.source, logical, inc, op)) => (FlowAlgorithm::KeyedAggregate, Some(FlowState::GroupAccumulators), true, "Fixed total typed keys/arguments; update groups and replace changed output rows"),
                    a::Operator::Distinct { .. } if enabled => (FlowAlgorithm::CountedDistinct, Some(FlowState::DistinctRepresentatives), true, "Keep counts and the first surviving ordered representative"),
                    a::Operator::Sort { .. } | a::Operator::TopK { .. } | a::Operator::Limit { .. } if enabled && fixed => (FlowAlgorithm::OrderedSelection, Some(FlowState::OrderedMembers), true, "Maintain ordered members; selected-row replacements propagate downstream"),
                    a::Operator::BindingRef { .. } => (FlowAlgorithm::BindingRead, None, false, "Lazy array binding, including binding-position identity"),
                    a::Operator::Materialize { .. } => (FlowAlgorithm::Materialize, None, false, "Separate presence and value demand; never force a binding at append"),
                    _ => (FlowAlgorithm::Deferred, None, false, "Scope, changing parameters, possible faults, or baseline mode requires demand-time evaluation"),
                }
            };
            nodes.push(FlowNode {
                id: ids[id],
                incremental: *id,
                logical: mapped.get(id).copied(),
                inputs,
                lazy_bindings,
                algorithm,
                maintained,
                retain_output: false,
                state,
                reason: reason.into(),
            });
        }
        let snapshot_inputs = nodes
            .iter()
            .filter(|n| !n.maintained)
            .flat_map(|n| n.inputs.iter().copied())
            .collect::<BTreeSet<_>>();
        for node in &mut nodes {
            node.retain_output = node.maintained
                && snapshot_inputs.contains(&node.id)
                && !matches!(node.algorithm, FlowAlgorithm::Access { .. });
            if !node.retain_output && node.state == Some(FlowState::OutputRows) {
                node.state = None;
            }
        }
        let append_order = nodes
            .iter()
            .filter(|n| n.maintained)
            .map(|n| n.id)
            .collect();
        let edges = nodes
            .iter()
            .filter(|n| n.maintained)
            .flat_map(|n| {
                n.inputs
                    .iter()
                    .enumerate()
                    .map(move |(port, from)| UpdateEdge {
                        from: *from,
                        to: n.id,
                        port,
                    })
            })
            .collect();
        let bindings = inc
            .bindings
            .iter()
            .filter_map(|b| ids.get(&b.root).map(|id| (b.binding, *id)))
            .collect();
        result.push(FlowPolicy {
            policy_id: inc.policy_id.clone(),
            nodes,
            bindings,
            append_order,
            edges,
        });
    }
    Ok(result)
}

fn key(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    inc: &IncrementalPolicyPlan,
    f: &a::Function,
    e: &LogicalExpr,
) -> Option<ColumnKey> {
    let LogicalExpr::Path {
        root: PathRootIr::Alias(alias),
        ..
    } = e
    else {
        return None;
    };
    let (column, source) = inc.functions[&f.name]
        .layout
        .columns
        .iter()
        .enumerate()
        .find_map(|(i, c)| match c {
            Column::Alias {
                name,
                source,
                raw: true,
                ..
            } if name == alias => Some((i, *source)),
            _ => None,
        })?;
    let field = eligibility::scan_field(program, policy, source, e)?;
    Some(ColumnKey {
        column,
        path: field.path,
        ty: field.ty,
    })
}

fn join_keys(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    inc: &IncrementalPolicyPlan,
    op: &a::Operator,
) -> Vec<(ColumnKey, ColumnKey)> {
    let a::Operator::Join {
        left, predicate, ..
    } = op
    else {
        return vec![];
    };
    let a::Shape::Rows(width) = inc.program.formulas[left.0].shape else {
        return vec![];
    };
    fn visit(e: &LogicalExpr, out: &mut Vec<(LogicalExpr, LogicalExpr)>) {
        match e {
            LogicalExpr::Binary {
                op: BinaryOpIr::And,
                left,
                right,
            } => {
                visit(left, out);
                visit(right, out);
            }
            LogicalExpr::Binary {
                op: BinaryOpIr::Eq,
                left,
                right,
            } => out.push((*left.clone(), *right.clone())),
            _ => (),
        }
    }
    let FunctionBody::Expressions(exprs) = &inc.functions[&predicate.name].body else {
        return vec![];
    };
    let mut equalities = Vec::new();
    for e in exprs {
        visit(e, &mut equalities);
    }
    equalities
        .into_iter()
        .filter_map(|(l, r)| {
            let mut l = key(program, policy, inc, predicate, &l)?;
            let mut r = key(program, policy, inc, predicate, &r)?;
            if l.column >= width {
                std::mem::swap(&mut l, &mut r);
            }
            if l.column >= width || r.column < width || l.ty != r.ty {
                return None;
            }
            r.column -= width;
            Some((l, r))
        })
        .collect()
}

fn typed_aggregate(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    inc: &IncrementalPolicyPlan,
    op: &a::Operator,
) -> bool {
    let a::Operator::Aggregate {
        keys, reductions, ..
    } = op
    else {
        return false;
    };
    op.functions().iter().all(|f| {
        let entry = &inc.functions[&f.name];
        if f.context_dependent || !entry.bindings.is_empty() {
            return false;
        }
        let exprs = match &entry.body {
            FunctionBody::Expressions(e) | FunctionBody::GroupKeys(e) => e,
            _ => return false,
        };
        exprs.iter().all(|e| {
            let ty = match e {
                LogicalExpr::Literal {
                    value: crate::core_ir::ir::LiteralIr::Number(_),
                } => Some(TypeIr::Number),
                _ => key(program, policy, inc, f, e).map(|k| k.ty),
            };
            ty.is_some_and(|ty| f.name == keys.name || ty == TypeIr::Number)
        })
    }) && !reductions.is_empty()
}

/// Logical analysis intentionally treats aggregate slots as `any`. Physical
/// maintenance can refine COUNT/SUM slots once the producing input is proven
/// maintained. This whitelist never treats unknown/optional values as total.
fn typed_function(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    inc: &IncrementalPolicyPlan,
    owner: a::NodeId,
    f: &a::Function,
) -> bool {
    let entry = &inc.functions[&f.name];
    if !entry.bindings.is_empty() || f.context_dependent {
        return false;
    }
    let ty = |e: &LogicalExpr| maintained_type(program, policy, inc, owner, f, e);
    match &entry.body {
        FunctionBody::Expressions(exprs) | FunctionBody::GroupKeys(exprs) => {
            exprs.iter().all(|e| ty(e).is_some())
        }
        FunctionBody::SortKeys(keys) => keys.iter().all(|k| match &k.key {
            LogicalSortKeyKind::Expression { expression } => {
                ty(expression).is_some_and(|t| eligibility::primitive(&t) || t == TypeIr::Null)
            }
            LogicalSortKeyKind::Stable { .. } => true,
        }),
        _ => false,
    }
}

fn maintained_type(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    inc: &IncrementalPolicyPlan,
    owner: a::NodeId,
    f: &a::Function,
    expr: &LogicalExpr,
) -> Option<TypeIr> {
    use crate::core_ir::ir::{LiteralIr, UnaryOpIr};
use crate::logical_plan::ir::{AggregateIr};
    let ty = |e: &LogicalExpr| maintained_type(program, policy, inc, owner, f, e);
    match expr {
        LogicalExpr::Literal { value } => Some(match value {
            LiteralIr::Number(_) => TypeIr::Number,
            LiteralIr::Boolean(_) => TypeIr::Boolean,
            LiteralIr::String(_) => TypeIr::String,
            LiteralIr::Null => TypeIr::Null,
            LiteralIr::Duration { .. } => TypeIr::Duration,
        }),
        LogicalExpr::Path { .. } => key(program, policy, inc, f, expr).map(|k| k.ty),
        LogicalExpr::GroupSlot { slot } => {
            let (id, keys, _) = aggregate_parent(inc, owner)?;
            let logical_id = inc.nodes.iter().find(|m| m.incremental == id)?.logical;
            let LogicalOperator::Aggregate { group_keys, .. } =
                &policy.nodes[logical_id.0 as usize].operator
            else {
                return None;
            };
            let expression = &group_keys.iter().find(|g| g.slot == *slot)?.expression;
            maintained_type(program, policy, inc, id, keys, expression)
        }
        LogicalExpr::AggregateSlot { slot } => {
            let (id, keys, _) = aggregate_parent(inc, owner)?;
            let logical_id = inc.nodes.iter().find(|m| m.incremental == id)?.logical;
            let LogicalOperator::Aggregate { aggregates, .. } =
                &policy.nodes[logical_id.0 as usize].operator
            else {
                return None;
            };
            let aggregate = aggregates.iter().find(|a| a.slot == *slot)?;
            match aggregate.function {
                AggregateIr::Count | AggregateIr::Sum => Some(TypeIr::Number),
                AggregateIr::Min | AggregateIr::Max
                    if keys.output != a::FunctionOutput::Tuple(0) =>
                {
                    Some(TypeIr::Number)
                }
                _ => None,
            }
        }
        LogicalExpr::Record { fields } => fields
            .iter()
            .all(|field| ty(&field.value).is_some())
            .then_some(TypeIr::Any),
        LogicalExpr::Array { items } => {
            items.iter().all(|e| ty(e).is_some()).then_some(TypeIr::Any)
        }
        LogicalExpr::Unary { op, expression } => {
            let t = ty(expression)?;
            match op {
                UnaryOpIr::Exists | UnaryOpIr::NotExists => Some(TypeIr::Boolean),
                UnaryOpIr::Not if t == TypeIr::Boolean => Some(t),
                UnaryOpIr::Positive | UnaryOpIr::Negate if t == TypeIr::Number => Some(t),
                _ => None,
            }
        }
        LogicalExpr::Binary { op, left, right } => {
            let l = ty(left)?;
            let r = ty(right)?;
            match op {
                BinaryOpIr::Eq | BinaryOpIr::Neq => Some(TypeIr::Boolean),
                BinaryOpIr::Gt | BinaryOpIr::Gte | BinaryOpIr::Lt | BinaryOpIr::Lte
                    if l == r
                        && matches!(
                            l,
                            TypeIr::Number | TypeIr::String | TypeIr::Timestamp | TypeIr::Duration
                        ) =>
                {
                    Some(TypeIr::Boolean)
                }
                BinaryOpIr::And | BinaryOpIr::Or if l == TypeIr::Boolean && r == l => Some(l),
                BinaryOpIr::Add | BinaryOpIr::Subtract | BinaryOpIr::Multiply
                    if l == TypeIr::Number && r == l =>
                {
                    Some(l)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn aggregate_parent(
    inc: &IncrementalPolicyPlan,
    mut id: a::NodeId,
) -> Option<(a::NodeId, &a::Function, &[a::Reduction])> {
    loop {
        match &inc.program.source.nodes[id.0] {
            a::Operator::Aggregate {
                keys, reductions, ..
            } => return Some((id, keys, reductions)),
            a::Operator::Filter { input, .. }
            | a::Operator::Sort { input, .. }
            | a::Operator::Limit { input, .. }
            | a::Operator::TopK { input, .. }
            | a::Operator::Project { input, .. }
            | a::Operator::Distinct { input } => id = *input,
            _ => return None,
        }
    }
}

pub(super) fn validate(plan: &PhysicalProgramPlan) -> Result<(), PhysicalPlanningError> {
    let fail = |s: &str| PhysicalPlanningError(s.into());
    if plan.dataflow.len() != plan.policies.len() {
        return Err(fail("physical dataflow policy count mismatch"));
    }
    for (pi, p) in plan.dataflow.iter().enumerate() {
        let inc = &plan.incremental.policies[pi];
        if p.policy_id != inc.policy_id {
            return Err(fail("physical dataflow policy mismatch"));
        }
        for (i, n) in p.nodes.iter().enumerate() {
            if n.id != OpId(i)
                || n.incremental.0 >= inc.program.source.nodes.len()
                || n.inputs.iter().chain(&n.lazy_bindings).any(|id| id.0 >= i)
            {
                return Err(fail("invalid physical dataflow references"));
            }
            if n.maintained
                && (!n.lazy_bindings.is_empty()
                    || n.inputs.iter().any(|i| !p.nodes[i.0].maintained))
            {
                return Err(fail("append work depends on lazy decision input"));
            }
            if let FlowAlgorithm::Access { implementation, .. } = &n.algorithm {
                if implementation.state().is_none_or(|s| {
                    plan.states
                        .get(s.0 as usize)
                        .is_none_or(|s| s.policy_index != pi)
                }) {
                    return Err(fail("invalid dataflow access state"));
                }
            }
        }
        if p.append_order
            != p.nodes
                .iter()
                .filter(|n| n.maintained)
                .map(|n| n.id)
                .collect::<Vec<_>>()
        {
            return Err(fail("incomplete dataflow update schedule"));
        }
        let edges = p
            .nodes
            .iter()
            .filter(|n| n.maintained)
            .flat_map(|n| {
                n.inputs
                    .iter()
                    .enumerate()
                    .map(move |(port, from)| UpdateEdge {
                        from: *from,
                        to: n.id,
                        port,
                    })
            })
            .collect::<Vec<_>>();
        if edges != p.edges {
            return Err(fail("inconsistent update routes"));
        }
    }
    Ok(())
}

pub(super) fn select_source_retention(plan: &mut PhysicalProgramPlan) {
    for state in &mut plan.states {
        if !matches!(state.layout, StateLayout::Rows) {
            continue;
        }
        let flow = &plan.dataflow[state.policy_index];
        let readers = flow.nodes.iter().filter(|n| matches!(&n.algorithm, FlowAlgorithm::Access { implementation: Algorithm::StreamScan { state: s }, .. } if *s == state.id)).collect::<Vec<_>>();
        if !readers.is_empty()
            && readers.iter().all(|reader| {
                flow.nodes
                    .iter()
                    .filter(|n| n.inputs.contains(&reader.id))
                    .all(|n| n.maintained)
            })
        {
            state.retention = Retention::TransientInput;
        }
    }
}
