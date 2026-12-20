use super::{
    analysis::{analyze, FieldSource, NodeAnalysis},
    rewrite::{replace_reference, RuleId},
    walk,
};
use crate::logical_plan::ir::*;
use crate::core_ir::ir::{TypeIr, UnaryOpIr};
use crate::logical_plan::ir::{PathRootIr};
use std::collections::BTreeSet;

pub(super) fn apply(
    program: &LogicalProgramPlan,
    rule: RuleId,
) -> Result<Option<LogicalProgramPlan>, String> {
    let analysis = analyze(program)?;
    let mut next = program.clone();
    for (policy, facts) in next.bundle.policies.iter_mut().zip(&analysis.policies) {
        match rule {
            RuleId::PruneRecordFields => {
                for b in 0..policy.bindings.len() {
                    let binding = policy.bindings[b].clone();
                    let root = binding.root;
                    let LogicalOperator::Materialize { input, mode, .. } =
                        policy.nodes[root.0 as usize].operator.clone()
                    else {
                        continue;
                    };
                    if mode == MaterializeMode::Array {
                        continue;
                    }
                    let LogicalOperator::Project {
                        input: source,
                        expression: LogicalExpr::Record { mut fields },
                    } = policy.nodes[input.0 as usize].operator.clone()
                    else {
                        continue;
                    };
                    let mut names = BTreeSet::new();
                    let mut whole = false;
                    walk::all_expressions(policy, &mut |e| {
                        walk::visit_expr(e, &mut |e| {
                            if let LogicalExpr::Path {
                                root: PathRootIr::Binding(name),
                                segments,
                            } = e
                            {
                                if *name == binding.name {
                                    if let Some(field) = segments.first() {
                                        names.insert(field.clone());
                                    } else {
                                        whole = true;
                                    }
                                }
                            }
                        })
                    });
                    if whole || names.is_empty() || policy.nodes.iter().any(|n| matches!(&n.operator, LogicalOperator::BindingRef { binding_name, .. } if *binding_name == binding.name)) { continue; }
                    // Laziness is per binding, not per record field: reading `b.keep`
                    // evaluates the whole projected record, so an unread field may
                    // only be dropped when it cannot fail.
                    if !total(&facts.nodes[input.0 as usize])
                        && fields
                            .iter()
                            .filter(|f| !names.contains(&f.name))
                            .any(|f| !safe_project_value(&f.value, source, policy))
                    {
                        continue;
                    }
                    let before = fields.len();
                    fields.retain(|f| names.contains(&f.name));
                    if fields.len() == before {
                        continue;
                    }
                    let mut ty = binding.result_type.clone();
                    prune_record_type(&mut ty, &names);
                    let projected = PlanNodeId(policy.nodes.len() as u32);
                    policy.nodes.push(PlanNode {
                        id: projected,
                        operator: LogicalOperator::Project {
                            input: source,
                            expression: LogicalExpr::Record { fields },
                        },
                    });
                    let new_root = PlanNodeId(policy.nodes.len() as u32);
                    policy.nodes.push(PlanNode {
                        id: new_root,
                        operator: LogicalOperator::Materialize {
                            input: projected,
                            mode,
                            result_type: ty.clone(),
                        },
                    });
                    policy.bindings[b].root = new_root;
                    policy.bindings[b].result_type = ty;
                    break;
                }
            }
            RuleId::PruneScanFields => {
                for node in &mut policy.nodes {
                    if let LogicalOperator::Scan {
                        required_fields, ..
                    } = &mut node.operator
                    {
                        let mut fields = BTreeSet::new();
                        for fact in &facts.nodes {
                            for field in fact
                                .properties
                                .required_fields
                                .iter()
                                .chain(&fact.demand.required_fields)
                                .chain(&fact.evaluation.required_fields)
                            {
                                if field.source == FieldSource::Node(node.id) {
                                    fields.insert(field.path.clone());
                                }
                            }
                        }
                        if !fields.contains(&Vec::new()) {
                            // Core temporal/ordering fields remain available independently of payload pruning.
                            fields.extend([
                                vec!["step".into()],
                                vec!["tool_call_id".into()],
                                vec!["metadata".into(), "timestamp".into()],
                            ]);
                            *required_fields = Some(fields.into_iter().collect());
                        }
                    }
                }
            }
            RuleId::PushFilterIntoJoin => {
                for i in 0..policy.nodes.len() {
                    if !total(&facts.nodes[i]) {
                        continue;
                    }
                    let LogicalOperator::Filter {
                        input,
                        phase,
                        predicate,
                    } = policy.nodes[i].operator.clone()
                    else {
                        continue;
                    };
                    let LogicalOperator::Join {
                        left,
                        right,
                        predicate: on,
                    } = policy.nodes[input.0 as usize].operator.clone()
                    else {
                        continue;
                    };
                    // Restrict to direct scans: alias identity cannot cross a binding/group boundary.
                    let Some(left_alias) = raw_alias(policy, left) else {
                        continue;
                    };
                    let Some(right_alias) = raw_alias(policy, right) else {
                        continue;
                    };
                    let mut aliases = BTreeSet::new();
                    walk::visit_expr(&predicate, &mut |e| {
                        if let LogicalExpr::Path {
                            root: PathRootIr::Alias(a),
                            ..
                        } = e
                        {
                            aliases.insert(a.clone());
                        }
                    });
                    let side = if aliases.len() == 1 && aliases.contains(&left_alias) {
                        Some(true)
                    } else if aliases.len() == 1 && aliases.contains(&right_alias) {
                        Some(false)
                    } else {
                        None
                    };
                    let Some(on_left) = side else {
                        continue;
                    };
                    let new_id = PlanNodeId(policy.nodes.len() as u32);
                    policy.nodes.push(PlanNode {
                        id: new_id,
                        operator: LogicalOperator::Filter {
                            input: if on_left { left } else { right },
                            phase,
                            predicate,
                        },
                    });
                    policy.nodes[i].operator = LogicalOperator::Join {
                        left: if on_left { new_id } else { left },
                        right: if on_left { right } else { new_id },
                        predicate: on,
                    };
                    // Recompute analysis after each structural rewrite, never reuse stale IDs.
                    break;
                }
            }
            RuleId::PruneAggregates => {
                // Keep every referenced slot across the policy; this is conservative across query scopes.
                let mut used = BTreeSet::new();
                walk::all_expressions(policy, &mut |e| {
                    walk::visit_expr(e, &mut |e| {
                        if let LogicalExpr::AggregateSlot { slot } = e {
                            used.insert(slot.0);
                        }
                    })
                });
                for (i, node) in policy.nodes.iter_mut().enumerate() {
                    if let LogicalOperator::Aggregate { aggregates, .. } = &mut node.operator {
                        // Keep a slot to distinguish global aggregation from GROUP BY-only
                        // behavior. The aggregate stage runs whole once the binding's value
                        // is demanded, so an unused slot may only go when it cannot fail.
                        if aggregates.iter().any(|a| used.contains(&a.slot.0)) {
                            aggregates.retain(|a| {
                                used.contains(&a.slot.0)
                                    || !(total(&facts.nodes[i])
                                        || matches!(
                                            a.function,
                                            crate::logical_plan::ir::AggregateIr::Count
                                        ) && a.argument.is_none())
                            });
                        }
                    }
                }
            }
            RuleId::SpecializeExistence => {
                for b in 0..policy.bindings.len() {
                    let binding = policy.bindings[b].clone();
                    let root = binding.root;
                    // Existence consumers never evaluate ordering or projection, so a
                    // one-row prefix is observationally identical.
                    if !existence_only(policy, &binding.name) {
                        continue;
                    }
                    let LogicalOperator::Materialize {
                        input,
                        mode: MaterializeMode::Array,
                        result_type,
                    } = policy.nodes[root.0 as usize].operator.clone()
                    else {
                        continue;
                    };
                    if matches!(
                        policy.nodes[input.0 as usize].operator,
                        LogicalOperator::Limit { count: 1, .. }
                    ) {
                        continue;
                    }
                    // Preserve the array type. Only consumers proving existence can observe this prefix.
                    let limit = PlanNodeId(policy.nodes.len() as u32);
                    policy.nodes.push(PlanNode {
                        id: limit,
                        operator: LogicalOperator::Limit { input, count: 1 },
                    });
                    // A root can belong to multiple bindings with different demands.
                    let new_root = PlanNodeId(policy.nodes.len() as u32);
                    policy.nodes.push(PlanNode {
                        id: new_root,
                        operator: LogicalOperator::Materialize {
                            input: limit,
                            mode: MaterializeMode::Array,
                            result_type,
                        },
                    });
                    policy.bindings[b].root = new_root;
                    break;
                }
            }
            RuleId::RemoveRedundantSort => {
                for i in 0..policy.nodes.len() {
                    let LogicalOperator::Sort { input, ref keys } = policy.nodes[i].operator else {
                        continue;
                    };
                    let duplicate = matches!(&policy.nodes[input.0 as usize].operator, LogicalOperator::Sort { keys: previous, .. } if keys == previous);
                    let singleton = matches!(
                        facts.nodes[input.0 as usize].properties.cardinality,
                        super::analysis::CardinalityBound::Known(0 | 1)
                    );
                    // A duplicate sort re-evaluates keys the kept sort already evaluates.
                    // A singleton sort still evaluates its keys once, so it may only go
                    // when those keys cannot fail.
                    if duplicate || (singleton && total(&facts.nodes[i])) {
                        replace_reference(policy, PlanNodeId(i as u32), input);
                    }
                }
            }
            RuleId::FoldConstants
            | RuleId::DeadBindings
            | RuleId::RemoveTrueFilter
            | RuleId::TopK
            | RuleId::ShareSubplans => unreachable!(),
        }
        walk::compact(policy)?;
    }
    Ok((next != *program).then_some(next))
}

fn total(node: &NodeAnalysis) -> bool {
    !node.properties.may_missing && !node.properties.may_error
}

fn safe_project_value(expr: &LogicalExpr, source: PlanNodeId, policy: &LogicalPolicyPlan) -> bool {
    match expr {
        LogicalExpr::Literal { .. } => true,
        LogicalExpr::AggregateSlot { slot } => {
            let mut stack = vec![source];
            let mut seen = BTreeSet::new();
            while let Some(id) = stack.pop() {
                if !seen.insert(id) {
                    continue;
                }
                let op = &policy.nodes[id.0 as usize].operator;
                if let LogicalOperator::Aggregate { aggregates, .. } = op {
                    return aggregates.iter().any(|a| {
                        a.slot == *slot
                            && matches!(
                                a.function,
                                crate::logical_plan::ir::AggregateIr::Count
                                    | crate::logical_plan::ir::AggregateIr::Sum
                            )
                    });
                }
                stack.extend(walk::inputs(op));
            }
            false
        }
        _ => false,
    }
}

fn prune_record_type(ty: &mut TypeIr, names: &BTreeSet<String>) {
    match ty {
        TypeIr::Optional { inner } => prune_record_type(inner, names),
        TypeIr::Object { fields } => fields.retain(|f| names.contains(&f.name)),
        _ => {}
    }
}

fn raw_alias(policy: &LogicalPolicyPlan, id: PlanNodeId) -> Option<String> {
    match &policy.nodes[id.0 as usize].operator {
        LogicalOperator::Scan { alias, .. } => Some(alias.clone()),
        LogicalOperator::TemporalFilter { input, .. } => raw_alias(policy, *input),
        _ => None,
    }
}

fn existence_only(policy: &LogicalPolicyPlan, name: &str) -> bool {
    fn visit(e: &LogicalExpr, name: &str, seen: &mut bool, unsafe_use: &mut bool) {
        if let LogicalExpr::Unary {
            op: UnaryOpIr::Exists | UnaryOpIr::NotExists,
            expression,
        } = e
        {
            if matches!(&**expression, LogicalExpr::Path { root: PathRootIr::Binding(b), segments } if b == name && segments.is_empty())
            {
                *seen = true;
                return;
            }
        }
        match e {
            LogicalExpr::Path {
                root: PathRootIr::Binding(b),
                ..
            } if b == name => *unsafe_use = true,
            LogicalExpr::Array { items } => {
                for x in items {
                    visit(x, name, seen, unsafe_use);
                }
            }
            LogicalExpr::Record { fields } => {
                for x in fields {
                    visit(&x.value, name, seen, unsafe_use);
                }
            }
            LogicalExpr::Unary { expression, .. } => visit(expression, name, seen, unsafe_use),
            LogicalExpr::Binary { left, right, .. } => {
                visit(left, name, seen, unsafe_use);
                visit(right, name, seen, unsafe_use);
            }
            LogicalExpr::CollectionQuantifier {
                collection,
                predicate,
                ..
            } => {
                visit(collection, name, seen, unsafe_use);
                visit(predicate, name, seen, unsafe_use);
            }
            _ => {}
        }
    }
    let mut clone = policy.clone();
    let mut seen = false;
    let mut unsafe_use = false;
    walk::all_expressions(&mut clone, &mut |e| {
        visit(e, name, &mut seen, &mut unsafe_use)
    });
    for n in &policy.nodes {
        if matches!(&n.operator, LogicalOperator::BindingRef { binding_name, .. } if binding_name == name)
        {
            unsafe_use = true;
        }
    }
    seen && !unsafe_use
}
