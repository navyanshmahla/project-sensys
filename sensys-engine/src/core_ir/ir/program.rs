//! A program: declarations, outputs and rules.

use super::expr::CoreExpr;
use super::query::{FieldMatch, Node, NodeId};
use crate::core_ir::ir::{FieldSchemaIr, LiteralIr, TypeIr};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const CORE_IR_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CoreProgram {
    pub version: u32,
    pub id: String,
    pub label: String,
    pub environment_id: String,
    /// Event kinds are data: adding one needs no engine change.
    pub event_kinds: Vec<EventKindDecl>,
    pub environment: Vec<FieldSchemaIr>,
    pub agents: Vec<String>,
    pub outputs: Vec<OutputDecl>,
    pub rules: Vec<Rule>,
    pub runtime: RuntimeSettings,
    /// Every extension the program uses, with the version it was built for.
    pub requires: Vec<ExtRef>,
    /// Questions answered outside the engine (`core_ir::judgments`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub judgments: Vec<JudgmentDecl>,
}

/// A yes/no question about a piece of content, answered by a model the
/// engine does not run. The answer arrives on the event it is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JudgmentDecl {
    pub name: String,
    pub question: String,
    /// Instructions for the model that answers (its system prompt). The
    /// engine only carries them to whoever runs the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

/// The schema of one kind of event. When `key` is set, events of this kind
/// are a union discriminated by that field: each variant adds its own fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct EventKindDecl {
    pub name: String,
    pub fields: Vec<FieldSchemaIr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<EventVariant>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct EventVariant {
    pub key: String,
    pub fields: Vec<FieldSchemaIr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

/// A named output; its kind (`ext::OutputKind`) says how emitted values combine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct OutputDecl {
    pub name: String,
    pub kind: String,
    /// The value when no rule emits.
    pub default: LiteralIr,
    /// The value when no rule emits, for decided events of these kinds;
    /// other kinds take `default`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub defaults: BTreeMap<String, LiteralIr>,
}

impl OutputDecl {
    /// The value when no rule emits for a decided event of `kind`.
    pub(crate) fn default_for(&self, kind: &str) -> &LiteralIr {
        self.defaults.get(kind).unwrap_or(&self.default)
    }
}

impl EventKindDecl {
    /// The fields of this kind's events. With `variant`, those of that
    /// variant (`None` when there is no such variant). Without, the common
    /// fields plus every field that all variants declare: its own type when
    /// they agree on it, else `any`.
    pub(crate) fn row_fields(&self, variant: Option<&str>) -> Option<Vec<FieldSchemaIr>> {
        let mut fields = self.fields.clone();
        match variant {
            Some(key) => {
                fields.extend(self.variants.iter().find(|v| v.key == key)?.fields.iter().cloned())
            }
            None => {
                let Some((first, rest)) = self.variants.split_first() else {
                    return Some(fields);
                };
                for field in &first.fields {
                    let others: Option<Vec<&FieldSchemaIr>> = rest
                        .iter()
                        .map(|v| v.fields.iter().find(|f| f.name == field.name))
                        .collect();
                    let Some(others) = others else { continue };
                    let same = others.iter().all(|f| f.ty == field.ty);
                    fields.push(FieldSchemaIr {
                        name: field.name.clone(),
                        ty: if same { field.ty.clone() } else { TypeIr::Any },
                        optional: field.optional || others.iter().any(|f| f.optional),
                        default: None,
                    });
                }
            }
        }
        Some(fields)
    }

    /// The variant `matching` narrows events of this kind to, if it does.
    pub(crate) fn matched<'a>(&self, matching: &'a [FieldMatch]) -> Option<&'a str> {
        let key = self.key.as_ref()?;
        matching.iter().find_map(|m| match &m.value {
            LiteralIr::String(s) if m.path.len() == 1 && &m.path[0] == key => Some(s.as_str()),
            _ => None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Rule {
    pub id: String,
    pub description: String,
    pub trigger: Trigger,
    pub lets: Vec<Let>,
    pub nodes: Vec<Node>,
    /// All must hold for the rule to pass. Evaluated in order; the first
    /// false fails the rule, the first fault decides missing or error.
    pub check: Vec<CoreExpr>,
    pub case: Case,
    /// The output this rule's case value goes to.
    pub emit: String,
    /// Where the rule came from, for diagnostics. Never affects meaning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origins: Option<RuleOrigins>,
}

/// A place in a front end's source: a `.sensys` span, or a Python call site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Origin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub line: usize,
    pub column: usize,
    /// The source text, on one line.
    pub text: String,
    /// The same thing as a reader should see it in a decision's reason,
    /// when the source line is not that (it holds more than the check).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<String>,
}

/// Origins of a rule's parts, index-aligned with the rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RuleOrigins {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<Origin>,
    /// One per trigger filter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Origin>,
    /// One per check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Origin>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lets: BTreeMap<String, Origin>,
    /// Where the pass and fail case values were written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<Origin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail: Option<Origin>,
}

/// Which decided events a rule applies to: kind, then field equalities,
/// then filters. A rule that does not apply emits nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Trigger {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matching: Vec<FieldMatch>,
    pub filters: Vec<CoreExpr>,
}

/// A named query, evaluated lazily and at most once per decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Let {
    pub name: String,
    pub root: NodeId,
    pub result_type: TypeIr,
}

/// The value emitted for each outcome of an applicable rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Case {
    pub pass: LiteralIr,
    pub fail: LiteralIr,
    pub missing: LiteralIr,
    pub error: LiteralIr,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct RuntimeSettings {
    /// Allowed lateness in nanoseconds; `None` is unbounded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lateness: Option<String>,
    /// The value each output receives for a malformed event, by output name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub malformed: BTreeMap<String, LiteralIr>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct ExtRef {
    pub kind: ExtKind,
    pub name: String,
    pub version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExtKind {
    Output,
    Aggregate,
    Function,
}

impl CoreProgram {
    /// The same program without diagnostics-only origins, for comparing
    /// what two front ends produced.
    pub(crate) fn without_origins(&self) -> Self {
        let mut program = self.clone();
        for rule in &mut program.rules {
            rule.origins = None;
        }
        for judgment in &mut program.judgments {
            judgment.origin = None;
        }
        for kind in &mut program.event_kinds {
            for variant in &mut kind.variants {
                variant.origin = None;
            }
        }
        program
    }
}

impl Rule {
    /// Every expression in the rule: trigger, checks and query operators.
    pub(crate) fn exprs(&self) -> impl Iterator<Item = &CoreExpr> {
        self.trigger
            .filters
            .iter()
            .chain(&self.check)
            .chain(self.nodes.iter().flat_map(|n| n.op.exprs()))
    }
}
