use super::{eligibility as e, ir::*};
use crate::incremental_plan::{ir::IncrementalDataflowPlan, validate_incremental_plan};
use crate::logical_plan::ir::*;
use crate::optimizer::analysis::{analyze, PolicyAnalysis};
use crate::core_ir::ir::TypeIr;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlanningMode {
    Standard,
    Baseline,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PhysicalPlanningResult {
    pub plan: PhysicalProgramPlan,
    pub mode: PlanningMode,
    pub diagnostics: Vec<PlanningDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PlanningDiagnostic {
    pub policy_id: String,
    pub node: PlanNodeId,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PhysicalPlanningError(pub String);
impl fmt::Display for PhysicalPlanningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PhysicalPlanningError {}

pub(crate) fn build_physical_plan(
    source: &IncrementalDataflowPlan,
) -> Result<PhysicalPlanningResult, PhysicalPlanningError> {
    build_with_mode(source, PlanningMode::Standard)
}

pub(crate) fn build_with_mode(
    incremental: &IncrementalDataflowPlan,
    mode: PlanningMode,
) -> Result<PhysicalPlanningResult, PhysicalPlanningError> {
    validate_incremental_plan(incremental).map_err(PhysicalPlanningError)?;
    let source = &incremental.source;
    let analysis = analyze(source).map_err(PhysicalPlanningError)?;
    let mut plan = PhysicalProgramPlan {
        version: PHYSICAL_PLAN_VERSION,
        source: source.clone(),
        incremental: incremental.clone(),
        contract: ExecutionContract::default(),
        policies: vec![],
        states: vec![],
        append: vec![],
        dataflow: vec![],
    };
    for (index, (policy, facts)) in source
        .bundle
        .policies
        .iter()
        .zip(&analysis.policies)
        .enumerate()
    {
        let mut nodes = Vec::new();
        for node in &policy.nodes {
            let mut inputs = e::inputs(&node.operator);
            let mapped = incremental.policies[index]
                .nodes
                .iter()
                .find(|n| n.logical == node.id)
                .unwrap();
            let formula = &incremental.policies[index].program.formulas[mapped.incremental.0];
            // A fixed total join should propagate deltas to downstream operators,
            // rather than being replaced by a decision-only indexed lookup.
            let delta_join = matches!(node.operator, LogicalOperator::Join { .. })
                && !formula.context_dependent
                && !formula.may_fault;
            let optimized = if mode == PlanningMode::Standard && !delta_join {
                specialize(source, policy, facts, index, node, &mut plan.states)
            } else {
                None
            };
            let algorithm = if let Some((algorithm, physical_inputs)) = optimized {
                inputs = physical_inputs;
                algorithm
            } else {
                baseline(policy, index, node, &mut plan.states)
            };
            nodes.push(PhysicalNode {
                id: node.id,
                semantic: node.operator.clone(),
                inputs,
                algorithm,
                demand: facts.nodes[node.id.0 as usize].demand.clone(),
                evaluation: facts.nodes[node.id.0 as usize].evaluation.clone(),
            });
        }
        // Expression binding references remain lazy dependencies, not eager input edges.
        let demanded: BTreeSet<_> = facts
            .requirements
            .iter()
            .chain(&facts.trigger)
            .flat_map(|f| f.dependencies.bindings.iter().copied())
            .collect();
        let roots: Vec<_> = policy
            .bindings
            .iter()
            .filter(|b| demanded.contains(&b.id))
            .map(|b| (b.id, b.root))
            .collect();
        let mut active = BTreeSet::new();
        let mut stack: Vec<_> = roots.iter().map(|(_, root)| *root).collect();
        while let Some(id) = stack.pop() {
            if !active.insert(id) {
                continue;
            }
            stack.extend(nodes[id.0 as usize].inputs.iter().copied());
            stack.extend(
                facts.nodes[id.0 as usize]
                    .local
                    .dependencies
                    .bindings
                    .iter()
                    .map(|b| policy.bindings[b.0 as usize].root),
            );
        }
        nodes.retain(|n| active.contains(&n.id));
        plan.policies.push(PhysicalPolicyPlan {
            policy_id: policy.policy_id.clone(),
            roots,
            nodes,
        });
    }
    compact_states(&mut plan);
    plan.append = append_routes(&plan.states);
    plan.dataflow = super::dataflow::build(&plan, mode)?;
    super::dataflow::select_source_retention(&mut plan);
    select_window_retention(&mut plan);
    super::validate::validate_structure(source, &plan)?;
    let diagnostics = plan
        .dataflow
        .iter()
        .flat_map(|policy| {
            policy.nodes.iter().filter_map(|node| {
                node.logical.map(|logical| PlanningDiagnostic {
                    policy_id: policy.policy_id.clone(),
                    node: logical,
                    reason: node.reason.clone(),
                })
            })
        })
        .collect();
    Ok(PhysicalPlanningResult {
        plan,
        mode,
        diagnostics,
    })
}

fn baseline(
    policy: &LogicalPolicyPlan,
    pi: usize,
    node: &PlanNode,
    states: &mut Vec<StateDeclaration>,
) -> Algorithm {
    match &node.operator {
        LogicalOperator::Scan { .. } => Algorithm::StreamScan {
            state: add_state(policy, pi, node.id, StateLayout::Rows, vec![], states),
        },
        LogicalOperator::BindingRef { .. } => Algorithm::BindingRead,
        LogicalOperator::TemporalFilter { .. } => Algorithm::TemporalCheck,
        LogicalOperator::Filter { .. } => Algorithm::PredicateFilter,
        LogicalOperator::Join { .. } => Algorithm::NestedLoopJoin,
        LogicalOperator::Aggregate { .. } => Algorithm::RecomputeAggregate,
        LogicalOperator::Sort { .. } => Algorithm::StableSort,
        LogicalOperator::Limit { .. } => Algorithm::Limit,
        LogicalOperator::TopK { .. } => Algorithm::BoundedTopK,
        LogicalOperator::Project { .. } => Algorithm::Projection,
        LogicalOperator::Distinct { .. } => Algorithm::StableDistinct,
        LogicalOperator::Materialize { .. } => Algorithm::LazyMaterialize,
    }
}

fn specialize(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    facts: &PolicyAnalysis,
    pi: usize,
    node: &PlanNode,
    states: &mut Vec<StateDeclaration>,
) -> Option<(Algorithm, Vec<PlanNodeId>)> {
    match &node.operator {
        LogicalOperator::Filter {
            input,
            phase: FilterPhase::Where,
            ..
        } => {
            let b = e::branch(policy, *input)?;
            if !b.filters.is_empty() {
                return None;
            }
            let pairs = e::lookup_keys(program, policy, facts, node.id, b.scan);
            if pairs.is_empty() {
                return None;
            }
            let (keys, probes) = pairs.into_iter().unzip();
            let state = add_state(
                policy,
                pi,
                b.scan,
                StateLayout::HashRows { keys },
                vec![],
                states,
            );
            Some((
                Algorithm::HashLookup {
                    state,
                    probes,
                    scopes: b.scopes,
                },
                vec![],
            ))
        }
        LogicalOperator::TemporalFilter { input, scope } => {
            if !matches!(
                policy.nodes[input.0 as usize].operator,
                LogicalOperator::Scan { .. }
            ) {
                return None;
            }
            let key = match scope {
                LogicalTemporalScope::Before { .. } | LogicalTemporalScope::WithinSteps { .. } => {
                    TypedField {
                        path: vec!["step".into()],
                        ty: TypeIr::Number,
                    }
                }
                LogicalTemporalScope::WithinDuration { .. } => TypedField {
                    path: vec!["metadata".into(), "timestamp".into()],
                    ty: TypeIr::Timestamp,
                },
            };
            let state = add_state(
                policy,
                pi,
                *input,
                StateLayout::OrderedRows { key },
                vec![],
                states,
            );
            Some((
                Algorithm::TemporalRange {
                    state,
                    scope: scope.clone(),
                },
                vec![],
            ))
        }
        LogicalOperator::Join { left, right, .. } => {
            let l = e::branch(policy, *left)?;
            let r = e::branch(policy, *right)?;
            if !l.filters.is_empty() || !r.filters.is_empty() {
                return None;
            }
            let pairs = e::join_keys(program, policy, facts, node.id, l.scan, r.scan);
            if pairs.is_empty() {
                return None;
            }
            let (keys, probes) = pairs.into_iter().unzip();
            let state = add_state(
                policy,
                pi,
                r.scan,
                StateLayout::HashRows { keys },
                vec![],
                states,
            );
            Some((
                Algorithm::IndexedJoin {
                    state,
                    probes,
                    right_scopes: r.scopes,
                },
                vec![*left],
            ))
        }
        LogicalOperator::Aggregate {
            input,
            group_keys,
            aggregates,
        } => {
            let b = e::summary_input(program, policy, facts, *input)?;
            if !e::aggregate_supported(program, policy, b.scan, group_keys, aggregates) {
                return None;
            }
            let layout = match b.window {
                None => StateLayout::Aggregates {
                    partition: b.keys,
                    groups: group_keys.clone(),
                    accumulators: aggregates.clone(),
                },
                Some(scope) => StateLayout::WindowedAggregates {
                    partition: b.keys,
                    groups: group_keys.clone(),
                    accumulators: aggregates.clone(),
                    scope,
                },
            };
            let state = add_state(policy, pi, b.scan, layout, b.filters, states);
            Some((
                Algorithm::MaintainedAggregate {
                    state,
                    probes: b.probes,
                },
                vec![],
            ))
        }
        LogicalOperator::TopK {
            input,
            keys,
            count: 1,
        } => latest(program, policy, facts, pi, *input, keys, states),
        LogicalOperator::Limit { input, count: 1 } => {
            let LogicalOperator::Sort { input, keys } = &policy.nodes[input.0 as usize].operator
            else {
                return None;
            };
            latest(program, policy, facts, pi, *input, keys, states)
        }
        _ => None,
    }
}

fn latest(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    facts: &PolicyAnalysis,
    pi: usize,
    input: PlanNodeId,
    keys: &[LogicalSortKey],
    states: &mut Vec<StateDeclaration>,
) -> Option<(Algorithm, Vec<PlanNodeId>)> {
    let b = e::summary_input(program, policy, facts, input)?;
    if b.window.is_some() || !e::latest_order(policy, b.scan, keys) {
        return None;
    }
    let state = add_state(
        policy,
        pi,
        b.scan,
        StateLayout::LatestRows { partition: b.keys },
        b.filters,
        states,
    );
    Some((
        Algorithm::LatestLookup {
            state,
            probes: b.probes,
        },
        vec![],
    ))
}

fn add_state(
    policy: &LogicalPolicyPlan,
    pi: usize,
    scan: PlanNodeId,
    layout: StateLayout,
    append_filters: Vec<LogicalExpr>,
    states: &mut Vec<StateDeclaration>,
) -> StateId {
    let LogicalOperator::Scan {
        tool,
        status,
        alias,
        required_fields,
    } = &policy.nodes[scan.0 as usize].operator
    else {
        unreachable!("eligibility only admits raw scans")
    };
    let id = StateId(states.len() as u32);
    let retention = if matches!(
        layout,
        StateLayout::Aggregates { .. }
            | StateLayout::WindowedAggregates { .. }
            | StateLayout::LatestRows { .. }
    ) {
        Retention::SummaryPerKey
    } else {
        Retention::AllRows
    };
    states.push(StateDeclaration {
        id,
        policy_index: pi,
        source_scan: scan,
        tool: tool.clone(),
        status: *status,
        alias: alias.clone(),
        event_fields: required_fields.clone(),
        append_filters,
        layout,
        retention,
        consumers: vec![],
    });
    id
}

fn compact_states(plan: &mut PhysicalProgramPlan) {
    let used: BTreeSet<_> = plan
        .policies
        .iter()
        .flat_map(|p| &p.nodes)
        .filter_map(|n| n.algorithm.state())
        .collect();
    plan.states.retain(|s| used.contains(&s.id));
    let mapping: BTreeMap<_, _> = plan
        .states
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, StateId(i as u32)))
        .collect();
    for state in &mut plan.states {
        state.id = mapping[&state.id];
    }
    for policy in &mut plan.policies {
        for node in &mut policy.nodes {
            if let Some(old) = node.algorithm.state() {
                let id = mapping[&old];
                node.algorithm.remap_state(id);
                plan.states[id.0 as usize].consumers.push(node.id);
            }
        }
    }
}

/// A reader's single conservative bound: any one of its scopes suffices,
/// since a row outside one scope is outside their intersection.
fn reader_bound(algorithm: &Algorithm) -> Option<(Option<u64>, Option<u128>)> {
    let scopes: &[LogicalTemporalScope] = match algorithm {
        Algorithm::HashLookup { scopes, .. } => scopes,
        Algorithm::TemporalRange { scope, .. } => std::slice::from_ref(scope),
        Algorithm::IndexedJoin { right_scopes, .. } => right_scopes,
        _ => return None,
    };
    scopes.iter().find_map(|scope| match scope {
        LogicalTemporalScope::WithinSteps { steps } => Some((Some(*steps), None)),
        LogicalTemporalScope::WithinDuration { nanoseconds } => {
            nanoseconds.parse::<u128>().ok().map(|ns| (None, Some(ns)))
        }
        LogicalTemporalScope::Before { .. } => None,
    })
}

/// Row stores whose every reader is window-bounded expire rows beyond the
/// widest bound of each kind. Summaries and transient inputs are untouched.
pub(super) fn select_window_retention(plan: &mut PhysicalProgramPlan) {
    for state in &mut plan.states {
        if state.retention != Retention::AllRows {
            continue;
        }
        let readers = plan.policies[state.policy_index]
            .nodes
            .iter()
            .filter(|n| n.algorithm.state() == Some(state.id));
        let (mut steps, mut nanoseconds) = (None::<u64>, None::<u128>);
        let mut bounded = false;
        for reader in readers {
            let Some((s, ns)) = reader_bound(&reader.algorithm) else {
                bounded = false;
                break;
            };
            bounded = true;
            steps = steps.into_iter().chain(s).max();
            nanoseconds = nanoseconds.into_iter().chain(ns).max();
        }
        if bounded {
            state.retention = Retention::Window { steps, nanoseconds };
        }
    }
}

pub(super) fn append_routes(states: &[StateDeclaration]) -> Vec<AppendRoute> {
    let mut routes = Vec::<AppendRoute>::new();
    for state in states {
        let action = match state.layout {
            StateLayout::Rows => AppendAction::StoreRow,
            StateLayout::HashRows { .. } => AppendAction::InsertHashRow,
            StateLayout::OrderedRows { .. } => AppendAction::InsertOrderedRow,
            StateLayout::LatestRows { .. } => AppendAction::ReplaceLatestRow,
            StateLayout::Aggregates { .. } => AppendAction::AccumulateCountSumMinMax,
            StateLayout::WindowedAggregates { .. } => AppendAction::AccumulateWindowed,
        };
        let update = AppendUpdate {
            state: state.id,
            action,
        };
        if let Some(route) = routes
            .iter_mut()
            .find(|r| r.tool == state.tool && r.status == state.status)
        {
            route.updates.push(update);
        } else {
            routes.push(AppendRoute {
                tool: state.tool.clone(),
                status: state.status,
                updates: vec![update],
            });
        }
    }
    routes
}
