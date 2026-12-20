use super::ir::TypedField;
use crate::logical_plan::ir::*;
use crate::optimizer::analysis::PolicyAnalysis;
use crate::core_ir::ir::types::*;

#[derive(Clone)]
pub(super) struct Branch {
    pub scan: PlanNodeId,
    pub scopes: Vec<LogicalTemporalScope>,
    pub filters: Vec<PlanNodeId>,
}

pub(super) fn branch(policy: &LogicalPolicyPlan, id: PlanNodeId) -> Option<Branch> {
    match &policy.nodes[id.0 as usize].operator {
        LogicalOperator::Scan { .. } => Some(Branch {
            scan: id,
            scopes: vec![],
            filters: vec![],
        }),
        LogicalOperator::TemporalFilter { input, scope } => {
            let mut b = branch(policy, *input)?;
            b.scopes.push(scope.clone());
            Some(b)
        }
        LogicalOperator::Filter {
            input,
            phase: FilterPhase::Where,
            ..
        } => {
            let mut b = branch(policy, *input)?;
            b.filters.push(id);
            Some(b)
        }
        _ => None,
    }
}

pub(super) fn primitive(ty: &TypeIr) -> bool {
    matches!(
        ty,
        TypeIr::Number | TypeIr::String | TypeIr::Boolean | TypeIr::Timestamp | TypeIr::Duration
    )
}

fn field_type(fields: &[FieldSchemaIr], path: &[String]) -> Option<TypeIr> {
    let (name, rest) = path.split_first()?;
    let field = fields.iter().find(|f| f.name == *name && !f.optional)?;
    if rest.is_empty() {
        return primitive(&field.ty).then(|| field.ty.clone());
    }
    let TypeIr::Object { fields } = &field.ty else {
        return None;
    };
    field_type(fields, rest)
}

fn event_field(
    program: &LogicalProgramPlan,
    tool: &str,
    status: Option<HistoricalStatusIr>,
    path: &[String],
) -> Option<TypeIr> {
    let tool = program.catalog.tools.iter().find(|t| t.name == tool)?;
    match path {
        [key] if key == "step" => Some(TypeIr::Number),
        [key] if matches!(key.as_str(), "tool_call_id" | "tool" | "status") => Some(TypeIr::String),
        [section, key] if section == "metadata" && key == "timestamp" => Some(TypeIr::Timestamp),
        [section, key]
            if section == "metadata" && matches!(key.as_str(), "agent_id" | "run_id") =>
        {
            Some(TypeIr::String)
        }
        [section, rest @ ..] if section == "args" => field_type(&tool.args, rest),
        [section, rest @ ..]
            if section == "result" && status == Some(HistoricalStatusIr::Completed) =>
        {
            field_type(&tool.result, rest)
        }
        _ => None,
    }
}

pub(super) fn scan_field(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    scan: PlanNodeId,
    expr: &LogicalExpr,
) -> Option<TypedField> {
    let LogicalOperator::Scan {
        tool,
        status,
        alias,
        ..
    } = &policy.nodes[scan.0 as usize].operator
    else {
        return None;
    };
    let LogicalExpr::Path {
        root: PathRootIr::Alias(name),
        segments,
    } = expr
    else {
        return None;
    };
    if name != alias {
        return None;
    }
    Some(TypedField {
        path: segments.clone(),
        ty: event_field(program, tool, Some(*status), segments)?,
    })
}

fn probe_type(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    expr: &LogicalExpr,
) -> Option<TypeIr> {
    match expr {
        LogicalExpr::Path {
            root: PathRootIr::Event,
            segments,
        } => event_field(program, &policy.trigger.tool, None, segments),
        LogicalExpr::Path {
            root: PathRootIr::Environment,
            segments,
        } => field_type(&program.catalog.environment.as_ref()?.fields, segments),
        LogicalExpr::Literal { value } => match value {
            LiteralIr::String(_) => Some(TypeIr::String),
            LiteralIr::Number(_) => Some(TypeIr::Number),
            LiteralIr::Boolean(_) => Some(TypeIr::Boolean),
            LiteralIr::Duration { .. } => Some(TypeIr::Duration),
            LiteralIr::Null => None,
        },
        _ => None,
    }
}

pub(super) fn parameter_key(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    scan: PlanNodeId,
    expr: &LogicalExpr,
) -> Option<(TypedField, LogicalExpr)> {
    let LogicalExpr::Binary {
        op: BinaryOpIr::Eq,
        left,
        right,
    } = expr
    else {
        return None;
    };
    for (stored, probe) in [
        (left.as_ref(), right.as_ref()),
        (right.as_ref(), left.as_ref()),
    ] {
        if let Some(field) = scan_field(program, policy, scan, stored) {
            if probe_type(program, policy, probe).as_ref() == Some(&field.ty) {
                return Some((field, probe.clone()));
            }
        }
    }
    None
}

pub(super) fn lookup_keys(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    facts: &PolicyAnalysis,
    filter: PlanNodeId,
    scan: PlanNodeId,
) -> Vec<(TypedField, LogicalExpr)> {
    if !facts.nodes[filter.0 as usize].is_total() {
        return vec![];
    }
    facts.nodes[filter.0 as usize]
        .conjuncts
        .iter()
        .filter_map(|c| parameter_key(program, policy, scan, &c.expression))
        .collect()
}

pub(super) fn join_keys(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    facts: &PolicyAnalysis,
    join: PlanNodeId,
    left: PlanNodeId,
    right: PlanNodeId,
) -> Vec<(TypedField, LogicalExpr)> {
    if !facts.nodes[join.0 as usize].is_total() {
        return vec![];
    }
    facts.nodes[join.0 as usize]
        .conjuncts
        .iter()
        .filter_map(|c| {
            let LogicalExpr::Binary {
                op: BinaryOpIr::Eq,
                left: a,
                right: b,
            } = &c.expression
            else {
                return None;
            };
            for (lhs, rhs) in [(a.as_ref(), b.as_ref()), (b.as_ref(), a.as_ref())] {
                if let (Some(l), Some(r)) = (
                    scan_field(program, policy, left, lhs),
                    scan_field(program, policy, right, rhs),
                ) {
                    if l.ty == r.ty {
                        return Some((r, lhs.clone()));
                    }
                }
            }
            None
        })
        .collect()
}

pub(super) struct SummaryInput {
    pub scan: PlanNodeId,
    pub filters: Vec<LogicalExpr>,
    pub keys: Vec<TypedField>,
    pub probes: Vec<LogicalExpr>,
    /// At most one bounded window (`WITHIN`); `BEFORE event.step` is implied
    /// for every admitted row and adds no bound.
    pub window: Option<LogicalTemporalScope>,
}

/// Summaries describe the latest admitted prefix, optionally restricted to one
/// sliding window. Residual inequalities against decision values and binding
/// inputs fall back.
pub(super) fn summary_input(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    facts: &PolicyAnalysis,
    input: PlanNodeId,
) -> Option<SummaryInput> {
    let b = branch(policy, input)?;
    let mut window = None;
    for scope in &b.scopes {
        match scope {
            LogicalTemporalScope::Before { anchor: LogicalExpr::Path { root: PathRootIr::Event, segments } } if segments.as_slice() == ["step"] => {}
            LogicalTemporalScope::WithinSteps { .. } | LogicalTemporalScope::WithinDuration { .. }
                if window.is_none() =>
            {
                window = Some(scope.clone());
            }
            _ => return None,
        }
    }
    let mut result = SummaryInput {
        scan: b.scan,
        filters: vec![],
        keys: vec![],
        probes: vec![],
        window,
    };
    for id in b.filters {
        let node = &facts.nodes[id.0 as usize];
        if !node.is_total() {
            return None;
        }
        for clause in &node.conjuncts {
            let deps = &clause.properties.dependencies;
            if !deps.event && !deps.environment && deps.bindings.is_empty() {
                result.filters.push(clause.expression.clone());
            } else {
                let (key, probe) = parameter_key(program, policy, b.scan, &clause.expression)?;
                result.keys.push(key);
                result.probes.push(probe);
            }
        }
    }
    Some(result)
}

pub(super) fn aggregate_supported(
    program: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
    scan: PlanNodeId,
    groups: &[LogicalGroupKey],
    aggregates: &[LogicalAggregate],
) -> bool {
    if groups
        .iter()
        .any(|g| scan_field(program, policy, scan, &g.expression).is_none())
    {
        return false;
    }
    aggregates.iter().all(|a| match (&a.function, &a.argument) {
        (AggregateIr::Count, None) => true,
        (AggregateIr::Sum | AggregateIr::Min | AggregateIr::Max, Some(expr)) => {
            scan_field(program, policy, scan, expr).is_some_and(|f| f.ty == TypeIr::Number)
                || matches!(
                    expr,
                    LogicalExpr::Literal {
                        value: LiteralIr::Number(_)
                    }
                )
        }
        _ => false,
    })
}

pub(super) fn latest_order(
    policy: &LogicalPolicyPlan,
    scan: PlanNodeId,
    keys: &[LogicalSortKey],
) -> bool {
    let LogicalOperator::Scan { alias, .. } = &policy.nodes[scan.0 as usize].operator else {
        return false;
    };
    matches!(keys, [
        LogicalSortKey { key: LogicalSortKeyKind::Stable { alias: a, key: StableKeyIr::Step }, direction: OrderDirectionIr::Desc },
        LogicalSortKey { key: LogicalSortKeyKind::Stable { alias: b, key: StableKeyIr::ToolCallId }, direction: OrderDirectionIr::Asc },
    ] if a == alias && b == alias)
}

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
