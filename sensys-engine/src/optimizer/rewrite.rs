use super::{scalar, walk};
use crate::logical_plan::ir::*;
use crate::core_ir::ir::{BinaryOpIr, LiteralIr};
use crate::logical_plan::ir::{PathRootIr};
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuleId {
    FoldConstants,
    DeadBindings,
    RemoveTrueFilter,
    TopK,
    ShareSubplans,
    PruneScanFields,
    PushFilterIntoJoin,
    PruneAggregates,
    SpecializeExistence,
    RemoveRedundantSort,
    PruneRecordFields,
}

/// Canonical application order for the fixed point: fold and remove dead work
/// first, then push and prune, then structural specializations, and share
/// subplans last to prefer sharing after pruning. This order is not a confluence claim.
pub(super) const RULES: [RuleId; 11] = [
    RuleId::FoldConstants,
    RuleId::DeadBindings,
    RuleId::RemoveTrueFilter,
    RuleId::PushFilterIntoJoin,
    RuleId::PruneAggregates,
    RuleId::PruneRecordFields,
    RuleId::PruneScanFields,
    RuleId::SpecializeExistence,
    RuleId::RemoveRedundantSort,
    RuleId::TopK,
    RuleId::ShareSubplans,
];

pub(super) fn precondition(rule: RuleId) -> &'static str {
    match rule {
        RuleId::FoldConstants => "Successful bounded exact literal evaluation; retain failing and dynamic expressions; preserve left short-circuiting",
        RuleId::DeadBindings => "No transitive path from a trigger or requirement to the lazy binding",
        RuleId::RemoveTrueFilter => "Predicate is literal TRUE; input evaluation is preserved",
        RuleId::TopK => "Limit directly consumes Sort; evaluate all ordering keys even for discarded rows",
        RuleId::ShareSubplans => "Structurally identical non-materialization nodes within the same policy context",
        RuleId::PruneScanFields => "All value and evaluation field requirements covered; no whole-event consumer",
        RuleId::PushFilterIntoJoin => "Total filter and both join subtrees; predicate depends on exactly one raw input alias",
        RuleId::PruneAggregates => "Unused slot and safe to omit evaluation; preserve at least one global aggregate",
        RuleId::SpecializeExistence => "Array query whose every binding consumer observes existence only",
        RuleId::RemoveRedundantSort => "Duplicate ordering, or proven zero/one input rows with keys that cannot fail",
        RuleId::PruneRecordFields => "Scalar/optional record, no whole-value consumer; discarded field evaluation cannot fail",
    }
}

pub(super) fn apply(
    program: &LogicalProgramPlan,
    rule: RuleId,
) -> Result<Option<LogicalProgramPlan>, String> {
    if matches!(
        rule,
        RuleId::PruneScanFields
            | RuleId::PushFilterIntoJoin
            | RuleId::PruneAggregates
            | RuleId::SpecializeExistence
            | RuleId::RemoveRedundantSort
            | RuleId::PruneRecordFields
    ) {
        return super::relational::apply(program, rule);
    }
    let mut next = program.clone();
    for policy in &mut next.bundle.policies {
        match rule {
            RuleId::FoldConstants => walk::all_expressions(policy, &mut fold),
            RuleId::DeadBindings => dead_bindings(policy),
            RuleId::RemoveTrueFilter => {
                for i in 0..policy.nodes.len() {
                    if let LogicalOperator::Filter {
                        input,
                        predicate:
                            LogicalExpr::Literal {
                                value: LiteralIr::Boolean(true),
                            },
                        ..
                    } = policy.nodes[i].operator
                    {
                        replace_reference(policy, PlanNodeId(i as u32), input);
                    }
                }
            }
            RuleId::TopK => {
                for i in 0..policy.nodes.len() {
                    if let LogicalOperator::Limit { input, count } = policy.nodes[i].operator {
                        if let LogicalOperator::Sort {
                            input: source,
                            ref keys,
                        } = policy.nodes[input.0 as usize].operator
                        {
                            policy.nodes[i].operator = LogicalOperator::TopK {
                                input: source,
                                keys: keys.clone(),
                                count,
                            };
                        }
                    }
                }
            }
            RuleId::ShareSubplans => {
                // Only exact expressions in the same policy/parameter context share nodes.
                for i in 0..policy.nodes.len() {
                    if matches!(
                        policy.nodes[i].operator,
                        LogicalOperator::Materialize { .. }
                    ) {
                        continue;
                    }
                    if let Some(previous) =
                        (0..i).find(|j| policy.nodes[*j].operator == policy.nodes[i].operator)
                    {
                        replace_reference(
                            policy,
                            PlanNodeId(i as u32),
                            PlanNodeId(previous as u32),
                        );
                    }
                }
            }
            RuleId::PruneScanFields
            | RuleId::PushFilterIntoJoin
            | RuleId::PruneAggregates
            | RuleId::SpecializeExistence
            | RuleId::RemoveRedundantSort
            | RuleId::PruneRecordFields => unreachable!(),
        }
        walk::compact(policy)?;
    }
    Ok((next != *program).then_some(next))
}

pub(super) fn replace_reference(policy: &mut LogicalPolicyPlan, old: PlanNodeId, new: PlanNodeId) {
    for node in &mut policy.nodes {
        walk::map_inputs(&mut node.operator, |id| if id == old { new } else { id });
    }
    for binding in &mut policy.bindings {
        if binding.root == old {
            binding.root = new;
        }
    }
}

fn binding_refs(e: &LogicalExpr, used: &mut BTreeSet<String>) {
    walk::visit_expr(e, &mut |expr| {
        if let LogicalExpr::Path {
            root: PathRootIr::Binding(name),
            ..
        } = expr
        {
            used.insert(name.clone());
        }
    });
}

fn dead_bindings(policy: &mut LogicalPolicyPlan) {
    let mut used = BTreeSet::new();
    for expr in policy
        .trigger
        .filters
        .iter()
        .chain(policy.requirements.iter().map(|r| &r.expression))
    {
        binding_refs(expr, &mut used);
    }
    loop {
        let before = used.len();
        let mut stack: Vec<_> = policy
            .bindings
            .iter()
            .filter(|b| used.contains(&b.name))
            .map(|b| b.root)
            .collect();
        let mut seen = BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let mut op = policy.nodes[id.0 as usize].operator.clone();
            if let LogicalOperator::BindingRef { binding_name, .. } = &op {
                used.insert(binding_name.clone());
            }
            walk::expressions(&mut op, &mut |e| binding_refs(e, &mut used));
            stack.extend(walk::inputs(&op));
        }
        if used.len() == before {
            break;
        }
    }
    policy.bindings.retain(|b| used.contains(&b.name));
}

pub(super) fn fold(e: &mut LogicalExpr) {
    match e {
        LogicalExpr::Literal { .. }
        | LogicalExpr::Path { .. }
        | LogicalExpr::GroupSlot { .. }
        | LogicalExpr::AggregateSlot { .. } => {}
        LogicalExpr::Array { items } => {
            for item in items {
                fold(item);
            }
        }
        LogicalExpr::Record { fields } => {
            for field in fields {
                fold(&mut field.value);
            }
        }
        LogicalExpr::Unary { expression, .. } => fold(expression),
        LogicalExpr::Binary { op, left, right } => {
            fold(left);
            // Short-circuit at the same point as evaluation; never visit a dead RHS.
            if matches!(
                (&**left, *op),
                (
                    LogicalExpr::Literal {
                        value: LiteralIr::Boolean(false)
                    },
                    BinaryOpIr::And
                ) | (
                    LogicalExpr::Literal {
                        value: LiteralIr::Boolean(true)
                    },
                    BinaryOpIr::Or
                )
            ) {
                *e = (**left).clone();
                return;
            }
            fold(right);
        }
        LogicalExpr::CollectionQuantifier {
            collection,
            predicate,
            ..
        } => {
            fold(collection);
            fold(predicate);
        }
    }
    let value = match e {
        LogicalExpr::Unary { op, expression } => match &**expression {
            LogicalExpr::Literal { value } => scalar::unary(*op, value),
            _ => None,
        },
        LogicalExpr::Binary { op, left, right } => match (&**left, &**right) {
            (LogicalExpr::Literal { value: l }, LogicalExpr::Literal { value: r }) => {
                scalar::binary(*op, l, r)
            }
            _ => None,
        },
        _ => None,
    };
    if let Some(value) = value {
        *e = LogicalExpr::Literal { value };
    }
}
