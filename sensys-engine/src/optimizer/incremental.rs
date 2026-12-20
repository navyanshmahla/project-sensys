//! Physical-planning inputs, not an executable maintenance plan. In particular,
//! discovering an equality does not authorize skipping rows that could fail.
use super::analysis::{Dependencies, ProgramAnalysis};
use crate::logical_plan::ir::*;
use crate::core_ir::ir::{BinaryOpIr};
use crate::logical_plan::ir::{AggregateIr, PathRootIr};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct IncrementalPreparation {
    pub policies: Vec<PolicyPreparation>,
    pub obligations: Vec<MaintenanceObligation>,
    pub physical_cost_dimensions: Vec<PhysicalCostDimension>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PolicyPreparation {
    pub policy_id: String,
    pub trigger_tool: String,
    pub nodes: Vec<NodePreparation>,
    pub trigger_inputs: Vec<InputClass>,
    pub requirement_inputs: Vec<InputClass>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct NodePreparation {
    pub node: PlanNodeId,
    /// Expression dependencies only, not an execution schedule for the operator.
    pub local_expression_inputs: InputClass,
    pub subtree_inputs: InputClass,
    pub local_expressions_total: bool,
    pub subtree_total: bool,
    /// Same order as NodeAnalysis.conjuncts. No movement across short-circuit guards.
    pub predicate_inputs: Vec<InputClass>,
    /// Candidate access keys from mandatory conjuncts only; the predicate stays intact.
    pub equality_keys: Vec<EqualityKey>,
    pub state_candidate: Option<StateCandidate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InputClass {
    Constant,
    HistoryOnly,
    DecisionOnly,
    HistoryAndDecision,
}

fn classify(deps: &Dependencies) -> InputClass {
    // Environment values have no immutability/version contract yet. Treat them
    // as decision inputs, never as constants suitable for an append-time cache.
    let decision = deps.event || deps.environment;
    match (deps.history, decision) {
        (true, true) => InputClass::HistoryAndDecision,
        (true, false) => InputClass::HistoryOnly,
        (false, true) => InputClass::DecisionOnly,
        (false, false) if deps.compile_time => InputClass::Constant,
        (false, false) => InputClass::DecisionOnly,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct EqualityKey {
    pub indexed: StreamField,
    pub probe: KeyProbe,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct StreamField {
    /// Scan or BindingRef introducing this alias, never an alias name alone.
    pub source: PlanNodeId,
    pub path: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum KeyProbe {
    Stream { field: StreamField },
    Decision { expression: LogicalExpr },
    Constant { expression: LogicalExpr },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum StateCandidate {
    Stream,
    Join,
    /// A boundary to maintain/query, not permission to expire shared history.
    TemporalBoundary {
        scope: LogicalTemporalScope,
    },
    /// Group expressions/arguments remain on this node in the accompanying plan.
    Aggregate {
        slots: Vec<(AggregateSlotId, AggregateIr)>,
    },
    OrderedRows {
        limit: Option<u64>,
    },
    DistinctValues,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MaintenanceObligation {
    PreserveLazyMissingAndErrorVisibility,
    InvalidateOnEnvironmentChanges,
    RespectDecisionFrontierAndWindowBoundaries,
    PreserveJoinMultiplicityAndOrdering,
    CheckAllConsumersBeforeEviction,
    RetainRequiredAuditEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PhysicalCostDimension {
    AppendWork,
    DecisionWork,
    ExpirationWork,
    RetainedStatePerKey,
    KeyCardinality,
    TransientMemory,
}

pub(super) fn prepare(
    plan: &LogicalProgramPlan,
    analysis: &ProgramAnalysis,
) -> IncrementalPreparation {
    let policies = plan
        .bundle
        .policies
        .iter()
        .zip(&analysis.policies)
        .map(|(policy, facts)| {
            let nodes = policy
                .nodes
                .iter()
                .zip(&facts.nodes)
                .map(|(node, facts)| {
                    let mut equality_keys = Vec::new();
                    let state_candidate = match &node.operator {
                        LogicalOperator::Scan { .. } => Some(StateCandidate::Stream),
                        LogicalOperator::TemporalFilter { scope, .. } => {
                            Some(StateCandidate::TemporalBoundary {
                                scope: scope.clone(),
                            })
                        }
                        LogicalOperator::Filter { predicate, .. } => {
                            extract_keys(policy, node.id, predicate, &mut equality_keys);
                            None
                        }
                        LogicalOperator::Join { predicate, .. } => {
                            extract_keys(policy, node.id, predicate, &mut equality_keys);
                            Some(StateCandidate::Join)
                        }
                        LogicalOperator::Aggregate { aggregates, .. } => {
                            Some(StateCandidate::Aggregate {
                                slots: aggregates.iter().map(|a| (a.slot, a.function)).collect(),
                            })
                        }
                        LogicalOperator::Sort { .. } => {
                            Some(StateCandidate::OrderedRows { limit: None })
                        }
                        LogicalOperator::TopK { count, .. } => Some(StateCandidate::OrderedRows {
                            limit: Some(*count),
                        }),
                        LogicalOperator::Distinct { .. } => Some(StateCandidate::DistinctValues),
                        LogicalOperator::BindingRef { .. }
                        | LogicalOperator::Limit { .. }
                        | LogicalOperator::Project { .. }
                        | LogicalOperator::Materialize { .. } => None,
                    };
                    NodePreparation {
                        node: node.id,
                        local_expression_inputs: classify(&facts.local.dependencies),
                        subtree_inputs: classify(&facts.properties.dependencies),
                        local_expressions_total: !facts.local.may_missing && !facts.local.may_error,
                        subtree_total: facts.is_total(),
                        predicate_inputs: facts
                            .conjuncts
                            .iter()
                            .map(|p| classify(&p.properties.dependencies))
                            .collect(),
                        equality_keys,
                        state_candidate,
                    }
                })
                .collect();
            PolicyPreparation {
                policy_id: policy.policy_id.clone(),
                trigger_tool: policy.trigger.tool.clone(),
                nodes,
                trigger_inputs: facts
                    .trigger
                    .iter()
                    .map(|p| classify(&p.dependencies))
                    .collect(),
                requirement_inputs: facts
                    .requirements
                    .iter()
                    .map(|p| classify(&p.dependencies))
                    .collect(),
            }
        })
        .collect();
    IncrementalPreparation {
        policies,
        obligations: vec![
            MaintenanceObligation::PreserveLazyMissingAndErrorVisibility,
            MaintenanceObligation::InvalidateOnEnvironmentChanges,
            MaintenanceObligation::RespectDecisionFrontierAndWindowBoundaries,
            MaintenanceObligation::PreserveJoinMultiplicityAndOrdering,
            MaintenanceObligation::CheckAllConsumersBeforeEviction,
            MaintenanceObligation::RetainRequiredAuditEvidence,
        ],
        physical_cost_dimensions: vec![
            PhysicalCostDimension::AppendWork,
            PhysicalCostDimension::DecisionWork,
            PhysicalCostDimension::ExpirationWork,
            PhysicalCostDimension::RetainedStatePerKey,
            PhysicalCostDimension::KeyCardinality,
            PhysicalCostDimension::TransientMemory,
        ],
    }
}

fn extract_keys(
    policy: &LogicalPolicyPlan,
    node: PlanNodeId,
    expr: &LogicalExpr,
    keys: &mut Vec<EqualityKey>,
) {
    match expr {
        LogicalExpr::Binary {
            op: BinaryOpIr::And,
            left,
            right,
        } => {
            extract_keys(policy, node, left, keys);
            extract_keys(policy, node, right, keys);
        }
        LogicalExpr::Binary {
            op: BinaryOpIr::Eq,
            left,
            right,
        } => {
            let pair = stream_field(policy, node, left)
                .map(|f| (f, right.as_ref()))
                .or_else(|| stream_field(policy, node, right).map(|f| (f, left.as_ref())));
            let Some((indexed, rhs)) = pair else { return };
            let probe = if let Some(field) = stream_field(policy, node, rhs) {
                if field.source == indexed.source {
                    return;
                }
                KeyProbe::Stream { field }
            } else {
                match rhs {
                    LogicalExpr::Literal { .. } => KeyProbe::Constant {
                        expression: rhs.clone(),
                    },
                    LogicalExpr::Path {
                        root: PathRootIr::Event | PathRootIr::Environment,
                        ..
                    } => KeyProbe::Decision {
                        expression: rhs.clone(),
                    },
                    _ => return,
                }
            };
            let key = EqualityKey { indexed, probe };
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        // An equality under OR, NOT, or a quantifier is not a mandatory access key.
        _ => {}
    }
}

fn stream_field(
    policy: &LogicalPolicyPlan,
    node: PlanNodeId,
    expr: &LogicalExpr,
) -> Option<StreamField> {
    let LogicalExpr::Path {
        root: PathRootIr::Alias(alias),
        segments,
    } = expr
    else {
        return None;
    };
    if segments.is_empty() {
        return None;
    }
    Some(StreamField {
        source: alias_source(policy, node, alias)?,
        path: segments.clone(),
    })
}

fn alias_source(policy: &LogicalPolicyPlan, node: PlanNodeId, name: &str) -> Option<PlanNodeId> {
    match &policy.nodes[node.0 as usize].operator {
        LogicalOperator::Scan { alias, .. } | LogicalOperator::BindingRef { alias, .. } => {
            (alias == name).then_some(node)
        }
        LogicalOperator::Join { left, right, .. } => {
            alias_source(policy, *left, name).or_else(|| alias_source(policy, *right, name))
        }
        LogicalOperator::TemporalFilter { input, .. }
        | LogicalOperator::Filter { input, .. }
        | LogicalOperator::Sort { input, .. }
        | LogicalOperator::Limit { input, .. }
        | LogicalOperator::TopK { input, .. }
        | LogicalOperator::Distinct { input } => alias_source(policy, *input, name),
        LogicalOperator::Aggregate { .. }
        | LogicalOperator::Project { .. }
        | LogicalOperator::Materialize { .. } => None,
    }
}
