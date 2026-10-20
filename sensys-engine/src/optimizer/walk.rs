use crate::logical_plan::ir::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn inputs(op: &LogicalOperator) -> Vec<PlanNodeId> {
    match op {
        LogicalOperator::Scan { .. } => vec![],
        LogicalOperator::BindingRef { binding_root, .. } => vec![*binding_root],
        LogicalOperator::Join { left, right, .. } => vec![*left, *right],
        LogicalOperator::TemporalFilter { input, .. }
        | LogicalOperator::Filter { input, .. }
        | LogicalOperator::Aggregate { input, .. }
        | LogicalOperator::Sort { input, .. }
        | LogicalOperator::Limit { input, .. }
        | LogicalOperator::TopK { input, .. }
        | LogicalOperator::Project { input, .. }
        | LogicalOperator::Distinct { input }
        | LogicalOperator::Materialize { input, .. } => vec![*input],
    }
}

pub(super) fn map_inputs(op: &mut LogicalOperator, mut f: impl FnMut(PlanNodeId) -> PlanNodeId) {
    match op {
        LogicalOperator::Scan { .. } => {}
        LogicalOperator::BindingRef { binding_root, .. } => *binding_root = f(*binding_root),
        LogicalOperator::Join { left, right, .. } => {
            *left = f(*left);
            *right = f(*right);
        }
        LogicalOperator::TemporalFilter { input, .. }
        | LogicalOperator::Filter { input, .. }
        | LogicalOperator::Aggregate { input, .. }
        | LogicalOperator::Sort { input, .. }
        | LogicalOperator::Limit { input, .. }
        | LogicalOperator::TopK { input, .. }
        | LogicalOperator::Project { input, .. }
        | LogicalOperator::Distinct { input }
        | LogicalOperator::Materialize { input, .. } => *input = f(*input),
    }
}

pub(super) fn expressions(op: &mut LogicalOperator, f: &mut impl FnMut(&mut LogicalExpr)) {
    match op {
        LogicalOperator::TemporalFilter { scope, .. } => match scope {
            LogicalTemporalScope::Before { anchor } => f(anchor),
            LogicalTemporalScope::WithinSteps { .. }
            | LogicalTemporalScope::WithinDuration { .. } => {}
        },
        LogicalOperator::Filter { predicate, .. } | LogicalOperator::Join { predicate, .. } => {
            f(predicate)
        }
        LogicalOperator::Aggregate {
            group_keys,
            aggregates,
            ..
        } => {
            for key in group_keys {
                f(&mut key.expression);
            }
            for agg in aggregates {
                if let Some(a) = &mut agg.argument {
                    f(a);
                }
            }
        }
        LogicalOperator::Sort { keys, .. } | LogicalOperator::TopK { keys, .. } => {
            for key in keys {
                if let LogicalSortKeyKind::Expression { expression } = &mut key.key {
                    f(expression);
                }
            }
        }
        LogicalOperator::Project { expression, .. } => f(expression),
        LogicalOperator::Scan { .. }
        | LogicalOperator::BindingRef { .. }
        | LogicalOperator::Limit { .. }
        | LogicalOperator::Distinct { .. }
        | LogicalOperator::Materialize { .. } => {}
    }
}

pub(super) fn visit_expr(e: &LogicalExpr, f: &mut impl FnMut(&LogicalExpr)) {
    f(e);
    match e {
        LogicalExpr::Array { items } => {
            for item in items {
                visit_expr(item, f);
            }
        }
        LogicalExpr::Record { fields } => {
            for field in fields {
                visit_expr(&field.value, f);
            }
        }
        LogicalExpr::Unary { expression, .. } => visit_expr(expression, f),
        LogicalExpr::Binary { left, right, .. } => {
            visit_expr(left, f);
            visit_expr(right, f);
        }
        LogicalExpr::CollectionQuantifier {
            collection,
            predicate,
            ..
        } => {
            visit_expr(collection, f);
            visit_expr(predicate, f);
        }
        LogicalExpr::Literal { .. }
        | LogicalExpr::Path { .. }
        | LogicalExpr::GroupSlot { .. }
        | LogicalExpr::AggregateSlot { .. } => {}
    }
}

pub(super) fn all_expressions(
    policy: &mut LogicalPolicyPlan,
    f: &mut impl FnMut(&mut LogicalExpr),
) {
    for expr in &mut policy.trigger.filters {
        f(expr);
    }
    for req in &mut policy.requirements {
        f(&mut req.expression);
    }
    for node in &mut policy.nodes {
        expressions(&mut node.operator, f);
    }
}

/// Rebuild in dependency order after rewrites and discard unreachable nodes.
pub(super) fn compact(policy: &mut LogicalPolicyPlan) -> Result<(), String> {
    fn copy(
        id: PlanNodeId,
        source: &[PlanNode],
        out: &mut Vec<PlanNode>,
        ids: &mut BTreeMap<PlanNodeId, PlanNodeId>,
        visiting: &mut BTreeSet<PlanNodeId>,
    ) -> Result<PlanNodeId, String> {
        if let Some(new) = ids.get(&id) {
            return Ok(*new);
        }
        if !visiting.insert(id) {
            return Err("cycle introduced by rewrite".into());
        }
        let mut op = source
            .get(id.0 as usize)
            .ok_or("dangling rewrite input")?
            .operator
            .clone();
        for input in inputs(&op) {
            copy(input, source, out, ids, visiting)?;
        }
        map_inputs(&mut op, |old| ids[&old]);
        let new = PlanNodeId(u32::try_from(out.len()).map_err(|_| "too many plan nodes")?);
        out.push(PlanNode {
            id: new,
            operator: op,
        });
        ids.insert(id, new);
        visiting.remove(&id);
        Ok(new)
    }
    let mut nodes = Vec::new();
    let mut ids = BTreeMap::new();
    let mut visiting = BTreeSet::new();
    for binding in &mut policy.bindings {
        binding.root = copy(
            binding.root,
            &policy.nodes,
            &mut nodes,
            &mut ids,
            &mut visiting,
        )?;
    }
    let binding_ids: BTreeMap<_, _> = policy
        .bindings
        .iter_mut()
        .enumerate()
        .map(|(i, b)| {
            b.id = BindingPlanId(i as u32);
            (b.name.clone(), b.id)
        })
        .collect();
    for node in &mut nodes {
        if let LogicalOperator::BindingRef {
            binding,
            binding_name,
            ..
        } = &mut node.operator
        {
            *binding = *binding_ids
                .get(binding_name)
                .ok_or("removed a live binding")?;
        }
    }
    policy.nodes = nodes;
    Ok(())
}
