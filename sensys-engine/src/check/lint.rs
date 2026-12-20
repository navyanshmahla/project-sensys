//! Language-level warnings: unused lets, agent IDs missing from `AGENTS`,
//! and tools no rule mentions while the `decision` output defaults to ALLOW.
use super::atoms::fold;
use super::questions::{subject_label, Raw};
use super::report::{FindingKind, SourceRef};
use super::source::Sources;
use crate::core_ir::ir::{CoreExpr, CoreProgram, NodeId, Op, PathRoot, Rule};
use crate::core_ir::tools::{declared_tools, matched_tool};
use crate::diagnostic::closest;
use crate::optimizer::reference::Value;
use crate::core_ir::ir::{BinaryOpIr, LiteralIr};
use std::collections::BTreeSet;

pub(super) fn lint(program: &CoreProgram, sources: &Sources) -> Vec<Raw> {
    let mut out = Vec::new();
    // Tools some rule mentions: as its trigger, or as a history source.
    let mut mentioned: BTreeSet<&str> = BTreeSet::new();
    for rule in &program.rules {
        mentioned.extend(matched_tool(&rule.trigger.matching));
        for node in &rule.nodes {
            if let Op::Scan { matching, .. } = &node.op {
                mentioned.extend(matched_tool(matching));
            }
        }
    }
    let allows_unmatched = program
        .outputs
        .iter()
        .any(|o| o.kind == "decision" && matches!(&o.default, LiteralIr::String(s) if s == "allow"));
    for tool in declared_tools(&program.event_kinds).unwrap_or_default() {
        // A tool read only as history is usually left to the default on
        // purpose; one no rule mentions was probably forgotten.
        if !mentioned.contains(tool.name.as_str()) && allows_unmatched {
            out.push(Raw {
                kind: FindingKind::UnguardedTool,
                tool: tool.name.clone(),
                policies: Vec::new(),
                message: format!(
                    "no policy mentions `{}` and RUNTIME.UNMATCHED_TOOL is ALLOW, so every call is allowed unchecked",
                    tool.name
                ),
                sources: sources.tool(&tool.name),
                subject: vec![format!("tool {}", tool.name)],
                because: Vec::new(),
            });
        }
    }
    for rule in &program.rules {
        unused_lets(rule, sources, &mut out);
        unknown_agents(program, rule, sources, &mut out);
    }
    out
}

fn raw(p: &Rule, kind: FindingKind, message: String, sources: Vec<SourceRef>) -> Raw {
    Raw {
        kind,
        tool: subject_label(p),
        policies: vec![p.id.clone()],
        message,
        sources,
        subject: vec![p.id.clone()],
        because: Vec::new(),
    }
}

fn unused_lets(p: &Rule, sources: &Sources, out: &mut Vec<Raw>) {
    let mut used = BTreeSet::new();
    for e in p.exprs() {
        e.walk(&mut |e| {
            if let CoreExpr::Path { root: PathRoot::Let(name), .. } = e {
                used.insert(name.clone());
            }
        });
    }
    for node in &p.nodes {
        if let Op::LetRef { name, .. } = &node.op {
            used.insert(name.clone());
        }
    }
    for l in p.lets.iter().filter(|l| !used.contains(&l.name)) {
        let message = format!("`{}` declares `{}` but never reads it", p.id, l.name);
        out.push(raw(p, FindingKind::UnusedBinding, message, sources.binding(&p.id, &l.name)));
    }
}

/// The nodes of a let's own query: everything below its root, up to (not
/// through) references to other lets.
fn let_nodes(p: &Rule, root: NodeId) -> Vec<NodeId> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Some(node) = p.nodes.iter().find(|n| n.id == id) {
            stack.extend(node.op.inputs());
        }
    }
    seen.into_iter().collect()
}

fn unknown_agents(program: &CoreProgram, p: &Rule, sources: &Sources, out: &mut Vec<Raw>) {
    if program.agents.is_empty() {
        return;
    }
    let known: Vec<&str> = program.agents.iter().map(String::as_str).collect();
    // Where each checked expression sits, for the source excerpt.
    let mut places: Vec<(Vec<SourceRef>, Vec<&CoreExpr>)> = Vec::new();
    for (i, e) in p.trigger.filters.iter().enumerate() {
        places.push((sources.check(&p.id, true, i), vec![e]));
    }
    for (i, e) in p.check.iter().enumerate() {
        places.push((sources.check(&p.id, false, i), vec![e]));
    }
    for l in &p.lets {
        let nodes = let_nodes(p, l.root);
        let exprs = p.nodes.iter().filter(|n| nodes.contains(&n.id)).flat_map(|n| n.op.exprs()).collect();
        places.push((sources.binding(&p.id, &l.name), exprs));
    }
    let mut reported = BTreeSet::new();
    for (place, exprs) in places {
        let mut ids = Vec::new();
        for e in exprs {
            e.walk(&mut |e| agent_literals(e, &mut ids));
        }
        for id in ids {
            if known.contains(&id.as_str()) || !reported.insert(id.clone()) {
                continue;
            }
            let hint = match closest(&id, known.iter().copied()) {
                Some(c) => format!("; did you mean \"{c}\"?"),
                None => format!("; AGENTS lists {}", known.join(", ")),
            };
            let message = format!("`{}` compares agent_id with \"{id}\", which is not in AGENTS{hint}", p.id);
            out.push(raw(p, FindingKind::UnknownAgent, message, place.clone()));
        }
    }
}

/// String literals compared (`==`, `!=`, `IN`, `NOT IN`) with an
/// `....metadata.agent_id` path.
fn agent_literals(e: &CoreExpr, out: &mut Vec<String>) {
    let CoreExpr::Binary { op, left, right } = e else { return };
    if !matches!(op, BinaryOpIr::Eq | BinaryOpIr::Neq | BinaryOpIr::In | BinaryOpIr::NotIn) {
        return;
    }
    let is_agent = |e: &CoreExpr| matches!(e, CoreExpr::Path { segments, .. } if segments.ends_with(&["metadata".to_string(), "agent_id".to_string()]));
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

