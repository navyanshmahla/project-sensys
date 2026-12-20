//! Facts a program reads but the engine cannot compute: a model's answers
//! about a piece of content, and which items are in the model's context.
//!
//! The engine runs no model. A program declares its questions
//! (`CoreProgram::judgments`); whoever hosts the model answers them and
//! writes each answer on the event it is about, as
//! `judgments.<name> = {answer, score}`. A rule reads that like any other
//! field, so an answer that is not there is MISSING. `demands` lists which
//! events each question must be answered on: it is the whole contract with
//! the model's host.
//!
//! What a question is about is fixed by the event's kind (`content`): the
//! arguments of a proposed call, the result of a completed one, the error
//! of a failed one, the text of a message.

use super::eval::admit::Malformed;
use super::eval::CoreEvent;
use super::ir::*;
use super::messages::MESSAGE;
use super::tools::{field, COMPLETED, FAILED, PROPOSED};
use crate::core_ir::value::{Exact, Value};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const JUDGMENTS: &str = "judgments";
pub(crate) const CONTEXT: &str = "context";

/// `judgments`: one optional `{answer, score}` per declared question.
pub(crate) fn judgments_field(declared: &[JudgmentDecl]) -> FieldSchemaIr {
    let answer = TypeIr::Object {
        fields: vec![field("answer", TypeIr::Boolean, false), field("score", TypeIr::Number, false)],
    };
    let fields = declared.iter().map(|d| field(&d.name, answer.clone(), true)).collect();
    field(JUDGMENTS, TypeIr::Object { fields }, true)
}

/// `context`: the ids of the items in the model's context when the event
/// is decided.
pub(crate) fn context_field() -> FieldSchemaIr {
    field(CONTEXT, TypeIr::Array { items: Box::new(TypeIr::String) }, true)
}

/// The extra fields of each event kind for a program that uses `withheld`,
/// `context` or judgments. A result can be withheld; anything that is
/// decided has a context; anything can be judged.
pub(crate) fn extra_fields(
    kind: &str,
    withheld: bool,
    context: bool,
    declared: &[JudgmentDecl],
) -> Vec<FieldSchemaIr> {
    let mut fields = Vec::new();
    if withheld && kind == COMPLETED {
        fields.push(super::tools::withheld_field());
    }
    if context && [PROPOSED, COMPLETED, MESSAGE].contains(&kind) {
        fields.push(context_field());
    }
    if !declared.is_empty() {
        fields.push(judgments_field(declared));
    }
    fields
}

/// The part of an event of `kind` a question is asked about.
pub(crate) fn content(kind: &str) -> Option<&'static str> {
    match kind {
        PROPOSED => Some("args"),
        COMPLETED => Some("result"),
        FAILED => Some("error"),
        MESSAGE => Some("text"),
        _ => None,
    }
}

/// Events a question must be answered on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Target {
    pub kind: String,
    /// One tool's events, or every event of the kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The field the question is about.
    pub content: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Demand {
    pub name: String,
    pub question: String,
    /// The system prompt the program gives the model for this question.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// Where some rule reads the answer. Empty when no rule does.
    pub on: Vec<Target>,
}

/// For each declared question, the events some rule reads its answer on:
/// the decided events of a rule that reads `event.judgments.<name>`, and
/// the history events of a scan whose rows are read that way.
pub(crate) fn demands(program: &CoreProgram) -> Vec<Demand> {
    let mut read: BTreeMap<&str, BTreeSet<Target>> = BTreeMap::new();
    let all: Vec<&str> = program.judgments.iter().map(|d| d.name.as_str()).collect();
    let target = |kind: &str, matching: &[FieldMatch]| Target {
        kind: kind.into(),
        tool: program
            .event_kinds
            .iter()
            .find(|k| k.name == kind)
            .and_then(|k| k.matched(matching))
            .map(String::from),
        content: content(kind),
    };
    for rule in &program.rules {
        let nodes: BTreeMap<NodeId, &Op> = rule.nodes.iter().map(|n| (n.id, &n.op)).collect();
        // The scans an alias's rows come from.
        let mut aliases: BTreeMap<&str, BTreeSet<Target>> = BTreeMap::new();
        for node in &rule.nodes {
            match &node.op {
                Op::Scan { kind, alias, matching, .. } => {
                    aliases.entry(alias).or_default().insert(target(kind, matching));
                }
                Op::LetRef { name, alias } => {
                    let mut found = BTreeSet::new();
                    let mut seen = BTreeSet::new();
                    scans_of_let(rule, &nodes, name, &mut seen, &mut |kind, matching| {
                        found.insert(target(kind, matching));
                    });
                    aliases.entry(alias).or_default().extend(found);
                }
                _ => {}
            }
        }
        let decided = target(&rule.trigger.kind, &rule.trigger.matching);
        for expr in rule.exprs() {
            expr.walk(&mut |e| {
                let CoreExpr::Path { root, segments } = e else { return };
                if segments.first().map(String::as_str) != Some(JUDGMENTS) {
                    return;
                }
                let targets: Vec<Target> = match root {
                    PathRoot::Event => vec![decided.clone()],
                    PathRoot::Alias(alias) => {
                        aliases.get(alias.as_str()).into_iter().flatten().cloned().collect()
                    }
                    _ => return,
                };
                // `x.judgments` alone reads every answer.
                let names: Vec<&str> = match segments.get(1) {
                    Some(name) => all.iter().copied().filter(|n| n == name).collect(),
                    None => all.clone(),
                };
                for name in names {
                    read.entry(name).or_default().extend(targets.iter().cloned());
                }
            });
        }
    }
    program
        .judgments
        .iter()
        .map(|d| {
            let targets = read.remove(d.name.as_str()).unwrap_or_default();
            // Every event of a kind covers each of its tools.
            let whole: BTreeSet<&str> =
                targets.iter().filter(|t| t.tool.is_none()).map(|t| t.kind.as_str()).collect();
            Demand {
                name: d.name.clone(),
                question: d.question.clone(),
                system: d.system.clone(),
                on: targets
                    .iter()
                    .filter(|t| t.tool.is_none() || !whole.contains(t.kind.as_str()))
                    .cloned()
                    .collect(),
            }
        })
        .collect()
}

/// Calls `found` with every scan under the let `name`, through let
/// references.
fn scans_of_let<'a>(
    rule: &'a Rule,
    nodes: &BTreeMap<NodeId, &'a Op>,
    name: &'a str,
    seen: &mut BTreeSet<&'a str>,
    found: &mut dyn FnMut(&str, &[FieldMatch]),
) {
    if !seen.insert(name) {
        return;
    }
    let Some(root) = rule.lets.iter().find(|l| l.name == name).map(|l| l.root) else {
        return;
    };
    let mut todo = vec![root];
    while let Some(id) = todo.pop() {
        match nodes.get(&id) {
            Some(Op::Scan { kind, matching, .. }) => found(kind, matching),
            Some(Op::LetRef { name, .. }) => scans_of_let(rule, nodes, name, seen, found),
            Some(op) => todo.extend(op.inputs()),
            None => {}
        }
    }
}

/// Admission: every score is between 0 and 1.
pub(crate) fn scores(event: &CoreEvent) -> Vec<Malformed> {
    let Value::Record(fields) = &event.value else { return Vec::new() };
    let Some(Value::Record(judgments)) = fields.get(JUDGMENTS) else { return Vec::new() };
    let (zero, one) = (Exact::integer(0), Exact::integer(1));
    judgments
        .iter()
        .filter_map(|(name, judgment)| match judgment {
            Value::Record(j) => match j.get("score") {
                Some(Value::Number(score)) if *score < zero || *score > one => Some(
                    Malformed::schema(format!("`{JUDGMENTS}.{name}.score` must be between 0 and 1")),
                ),
                _ => None,
            },
            _ => None,
        })
        .collect()
}
