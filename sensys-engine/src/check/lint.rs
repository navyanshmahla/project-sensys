//! Language-level warnings: unused bindings, agent IDs missing from `AGENTS`,
//! and tools no policy mentions while `RUNTIME.UNMATCHED_TOOL` is ALLOW.
use super::atoms::fold;
use super::questions::Raw;
use super::report::{FindingKind, SourceRef};
use super::source::Sources;
use crate::diagnostic::closest;
use crate::optimizer::reference::Value;
use crate::policy_ir::{
    BinaryOpIr, CompiledPolicyProgramIr, DecisionIr, ExprIr, PathRootIr, PolicyRuleIr, QueryIr,
    RelationIr, RelationSourceIr, TemporalScopeIr,
};
use std::collections::BTreeSet;

pub(super) fn lint(program: &CompiledPolicyProgramIr, sources: Option<&Sources>) -> Vec<Raw> {
    let mut out = Vec::new();
    // Tools some policy mentions: as its trigger, or as a history source.
    let mut mentioned: BTreeSet<&str> = BTreeSet::new();
    for p in &program.bundle.policies {
        mentioned.insert(&p.trigger.tool);
        for b in &p.bindings {
            for r in relations(&b.query) {
                if let RelationSourceIr::ToolStream { tool, .. } = &r.source {
                    mentioned.insert(tool);
                }
            }
        }
    }
    for tool in &program.tool_registry {
        // A tool read only as history is usually left to UNMATCHED_TOOL on
        // purpose; one no policy mentions was probably forgotten.
        if !mentioned.contains(tool.name.as_str()) && program.runtime.unmatched_tool == DecisionIr::Allow {
            out.push(Raw {
                kind: FindingKind::UnguardedTool,
                tool: tool.name.clone(),
                policies: Vec::new(),
                message: format!(
                    "no policy mentions `{}` and RUNTIME.UNMATCHED_TOOL is ALLOW, so every call is allowed unchecked",
                    tool.name
                ),
                sources: sources.map(|s| s.tool(&tool.name)).unwrap_or_default(),
                subject: vec![format!("tool {}", tool.name)],
                because: Vec::new(),
            });
        }
    }
    for p in &program.bundle.policies {
        unused_bindings(p, sources, &mut out);
        unknown_agents(program, p, sources, &mut out);
    }
    out
}

fn raw(p: &PolicyRuleIr, kind: FindingKind, message: String, sources: Vec<SourceRef>) -> Raw {
    Raw {
        kind,
        tool: p.trigger.tool.clone(),
        policies: vec![p.policy_id.clone()],
        message,
        sources,
        subject: vec![p.policy_id.clone()],
        because: Vec::new(),
    }
}

fn unused_bindings(p: &PolicyRuleIr, sources: Option<&Sources>, out: &mut Vec<Raw>) {
    let mut used = BTreeSet::new();
    for e in p.trigger.filters.iter().chain(&p.requirements) {
        each_expr(e, &mut |e| note_binding(e, &mut used));
    }
    for b in &p.bindings {
        each_query_expr(&b.query, &mut |e| note_binding(e, &mut used));
        for r in relations(&b.query) {
            if let RelationSourceIr::Binding { name } = &r.source {
                used.insert(name.clone());
            }
        }
    }
    for b in p.bindings.iter().filter(|b| !used.contains(&b.name)) {
        let message = format!("`{}` declares `{}` but never reads it", p.policy_id, b.name);
        let refs = sources.map(|s| s.binding(&p.policy_id, &b.name)).unwrap_or_default();
        out.push(raw(p, FindingKind::UnusedBinding, message, refs));
    }
}

fn note_binding(e: &ExprIr, used: &mut BTreeSet<String>) {
    if let ExprIr::Path { root: PathRootIr::Binding(name), .. } = e {
        used.insert(name.clone());
    }
}

fn unknown_agents(program: &CompiledPolicyProgramIr, p: &PolicyRuleIr, sources: Option<&Sources>, out: &mut Vec<Raw>) {
    if program.agents.is_empty() {
        return;
    }
    let known: Vec<&str> = program.agents.iter().map(String::as_str).collect();
    // Where each checked expression sits, for the source excerpt.
    let mut places: Vec<(Vec<SourceRef>, Vec<&ExprIr>)> = Vec::new();
    let refs = |f: &dyn Fn(&Sources) -> Vec<SourceRef>| sources.map(f).unwrap_or_default();
    for (i, e) in p.trigger.filters.iter().enumerate() {
        places.push((refs(&|s| s.check(&p.policy_id, true, i)), vec![e]));
    }
    for (i, e) in p.requirements.iter().enumerate() {
        places.push((refs(&|s| s.check(&p.policy_id, false, i)), vec![e]));
    }
    for b in &p.bindings {
        let mut exprs = Vec::new();
        each_query_expr(&b.query, &mut |e| exprs.push(e));
        places.push((refs(&|s| s.binding(&p.policy_id, &b.name)), exprs));
    }
    let mut reported = BTreeSet::new();
    for (place, exprs) in places {
        let mut ids = Vec::new();
        for e in exprs {
            each_expr(e, &mut |e| agent_literals(e, &mut ids));
        }
        for id in ids {
            if known.contains(&id.as_str()) || !reported.insert(id.clone()) {
                continue;
            }
            let hint = match closest(&id, known.iter().copied()) {
                Some(c) => format!("; did you mean \"{c}\"?"),
                None => format!("; AGENTS lists {}", known.join(", ")),
            };
            let message = format!("`{}` compares agent_id with \"{id}\", which is not in AGENTS{hint}", p.policy_id);
            out.push(raw(p, FindingKind::UnknownAgent, message, place.clone()));
        }
    }
}

/// String literals compared (`==`, `!=`, `IN`, `NOT IN`) with an
/// `....metadata.agent_id` path.
fn agent_literals(e: &ExprIr, out: &mut Vec<String>) {
    let ExprIr::Binary { op, left, right } = e else { return };
    if !matches!(op, BinaryOpIr::Eq | BinaryOpIr::Neq | BinaryOpIr::In | BinaryOpIr::NotIn) {
        return;
    }
    let is_agent = |e: &ExprIr| matches!(e, ExprIr::Path { segments, .. } if segments.ends_with(&["metadata".to_string(), "agent_id".to_string()]));
    let other = if is_agent(left) {
        right
    } else if is_agent(right) && matches!(op, BinaryOpIr::Eq | BinaryOpIr::Neq) {
        left
    } else {
        return;
    };
    match fold(other) {
        Some(Ok(Value::String(s))) => out.push(s),
        Some(Ok(Value::Array(items))) => out.extend(items.into_iter().filter_map(|v| match v {
            Value::String(s) => Some(s),
            _ => None,
        })),
        _ => {}
    }
}

/// Calls `f` on `e` and every subexpression.
fn each_expr<'e>(e: &'e ExprIr, f: &mut dyn FnMut(&'e ExprIr)) {
    f(e);
    match e {
        ExprIr::Array { items } => items.iter().for_each(|i| each_expr(i, f)),
        ExprIr::Record { fields } => fields.iter().for_each(|x| each_expr(&x.value, f)),
        ExprIr::Unary { expr, .. } => each_expr(expr, f),
        ExprIr::Binary { left, right, .. } => {
            each_expr(left, f);
            each_expr(right, f);
        }
        ExprIr::Aggregate { argument, .. } => {
            if let Some(a) = argument {
                each_expr(a, f);
            }
        }
        ExprIr::CollectionQuantifier { collection, predicate, .. } => {
            each_expr(collection, f);
            each_expr(predicate, f);
        }
        ExprIr::Literal { .. } | ExprIr::Path { .. } => {}
    }
}

fn relations(q: &QueryIr) -> impl Iterator<Item = &RelationIr> {
    std::iter::once(&q.from).chain(q.joins.iter().map(|j| &j.relation))
}

/// Calls `f` on every expression (and subexpression) of a query.
fn each_query_expr<'e>(q: &'e QueryIr, f: &mut dyn FnMut(&'e ExprIr)) {
    let mut top: Vec<&ExprIr> = vec![&q.select.value];
    top.extend(&q.filters);
    top.extend(&q.group_by);
    top.extend(q.having.as_ref());
    top.extend(q.order_by.iter().map(|o| &o.expr));
    top.extend(q.joins.iter().map(|j| &j.on));
    for scope in relations(q).filter_map(|r| r.temporal.as_ref()).chain(q.temporal.as_ref()) {
        if let TemporalScopeIr::Before { anchor } = scope {
            top.push(anchor);
        }
    }
    for e in top {
        each_expr(e, f);
    }
}
