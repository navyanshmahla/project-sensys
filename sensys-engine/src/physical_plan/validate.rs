use super::{
    ir::*,
    planner::{append_routes, build_with_mode, PhysicalPlanningError, PlanningMode},
};
use crate::logical_plan::ir::*;
use crate::optimizer::analysis::analyze;
use std::collections::{BTreeMap, BTreeSet};

/// Recheck both structural contracts and deterministic algorithm eligibility.
/// The caller supplies the original logical plan; a mutated embedded contract
/// cannot authorize a different policy. This is not a runtime-equivalence proof.
pub(crate) fn validate_physical_plan(
    source: &crate::incremental_plan::ir::IncrementalDataflowPlan,
    plan: &PhysicalProgramPlan,
    mode: PlanningMode,
) -> Result<(), PhysicalPlanningError> {
    crate::incremental_plan::validate_incremental_plan(source).map_err(PhysicalPlanningError)?;
    if plan.incremental != *source {
        return Err(PhysicalPlanningError("incremental source mismatch".into()));
    }
    validate_structure(&source.source, plan)?;
    let expected = build_with_mode(source, mode)?;
    if expected.plan != *plan {
        return Err(PhysicalPlanningError("physical plan differs from validated deterministic lowering (algorithm, residual, fields or state contract)".into()));
    }
    Ok(())
}

pub(super) fn validate_structure(
    source: &LogicalProgramPlan,
    plan: &PhysicalProgramPlan,
) -> Result<(), PhysicalPlanningError> {
    analyze(source).map_err(PhysicalPlanningError)?;
    let fail = |s: &str| PhysicalPlanningError(s.into());
    if plan.version != PHYSICAL_PLAN_VERSION
        || plan.source != *source
        || plan.incremental.source != *source
        || plan.contract != ExecutionContract::default()
    {
        return Err(fail(
            "unsupported version or mismatched semantic/execution contract",
        ));
    }
    if plan.policies.len() != source.bundle.policies.len() {
        return Err(fail("policy count mismatch"));
    }
    let mut consumers = BTreeMap::<StateId, Vec<PlanNodeId>>::new();
    for (pi, (physical, logical)) in plan
        .policies
        .iter()
        .zip(&source.bundle.policies)
        .enumerate()
    {
        if physical.policy_id != logical.policy_id {
            return Err(fail("policy identity mismatch"));
        }
        let mut ids = BTreeSet::new();
        for node in &physical.nodes {
            let Some(origin) = logical.nodes.get(node.id.0 as usize) else {
                return Err(fail("unknown source node"));
            };
            if !ids.insert(node.id) || origin.operator != node.semantic {
                return Err(fail("duplicate node or changed source operation"));
            }
            if node.inputs.iter().any(|input| input.0 >= node.id.0) {
                return Err(fail("physical edge must point backward"));
            }
            if let Some(id) = node.algorithm.state() {
                let Some(state) = plan.states.get(id.0 as usize) else {
                    return Err(fail("unknown state"));
                };
                if state.id != id || state.policy_index != pi {
                    return Err(fail("cross-policy or invalid state reference"));
                }
                consumers.entry(id).or_default().push(node.id);
            }
        }
        for node in &physical.nodes {
            if node.inputs.iter().any(|id| !ids.contains(id)) {
                return Err(fail("physical input missing"));
            }
        }
        let mut bindings = BTreeSet::new();
        for (binding, root) in &physical.roots {
            if !bindings.insert(*binding)
                || !ids.contains(root)
                || logical
                    .bindings
                    .get(binding.0 as usize)
                    .is_none_or(|b| b.root != *root)
            {
                return Err(fail("invalid binding entry point"));
            }
        }
    }
    for (index, state) in plan.states.iter().enumerate() {
        if state.id.0 as usize != index || consumers.get(&state.id) != Some(&state.consumers) {
            return Err(fail(
                "state identity/consumer mismatch or unreachable state",
            ));
        }
        let Some(policy) = source.bundle.policies.get(state.policy_index) else {
            return Err(fail("unknown state policy"));
        };
        let Some(PlanNode {
            operator:
                LogicalOperator::Scan {
                    tool,
                    status,
                    alias,
                    ..
                },
            ..
        }) = policy.nodes.get(state.source_scan.0 as usize)
        else {
            return Err(fail("state source is not a scan"));
        };
        if *tool != state.tool || *status != state.status || *alias != state.alias {
            return Err(fail("state source mismatch"));
        }
        let summary = matches!(
            state.layout,
            StateLayout::Aggregates { .. }
                | StateLayout::WindowedAggregates { .. }
                | StateLayout::LatestRows { .. }
        );
        if (state.retention == Retention::SummaryPerKey) != summary
            || (matches!(state.retention, Retention::Window { .. }) && summary)
        {
            return Err(fail("invalid retention contract"));
        }
    }
    if plan.append != append_routes(&plan.states) {
        return Err(fail(
            "append dispatch is incomplete or inconsistent with state layouts",
        ));
    }
    super::dataflow::validate(plan)?;
    Ok(())
}
