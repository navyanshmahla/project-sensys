//! Draft programs: what front ends build. A draft is core IR in which each
//! rule names its queries (`query::Query`) instead of listing `lets` and
//! `nodes`, and `requires` is left out.
//!
//! `finish` plans every query (`query::plan_query`), types each let
//! (`infer`), fills `requires` and runs the schema check. `.sensys` and the
//! Python SDK both go through it, so equal drafts give equal programs.

pub(crate) mod query;

use super::ext::Registry;
use super::infer;
use super::ir::*;
use super::validate::{used_extensions, validate_schema};
use query::{plan_query, Query};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DraftProgram {
    pub version: u32,
    pub id: String,
    pub label: String,
    pub environment_id: String,
    pub event_kinds: Vec<EventKindDecl>,
    #[serde(default)]
    pub environment: Vec<FieldSchemaIr>,
    #[serde(default)]
    pub agents: Vec<String>,
    pub outputs: Vec<OutputDecl>,
    pub rules: Vec<DraftRule>,
    pub runtime: RuntimeSettings,
    #[serde(default)]
    pub judgments: Vec<JudgmentDecl>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DraftRule {
    pub id: String,
    #[serde(default)]
    pub description: String,
    pub trigger: Trigger,
    /// In order: each query sees the ones before it.
    #[serde(default)]
    pub queries: Vec<NamedQuery>,
    pub check: Vec<CoreExpr>,
    pub case: Case,
    pub emit: String,
    #[serde(default)]
    pub origins: Option<RuleOrigins>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NamedQuery {
    pub name: String,
    pub query: Query,
}

/// Why a draft could not be finished, and where.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct DraftError {
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// The query whose planning failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

impl std::fmt::Display for DraftError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.rule, &self.query) {
            (Some(r), Some(q)) => write!(f, "rule `{r}`, query `{q}`: {}", self.message),
            (Some(r), None) => write!(f, "rule `{r}`: {}", self.message),
            _ => write!(f, "{}", self.message),
        }
    }
}

/// The finished, schema-checked program.
pub(crate) fn finish(
    draft: DraftProgram,
    registry: &Registry,
) -> Result<CoreProgram, Vec<DraftError>> {
    let ctx = infer::Context {
        event_kinds: &draft.event_kinds,
        environment: &draft.environment,
        registry,
    };
    let rules = draft
        .rules
        .iter()
        .map(|r| plan_rule(&ctx, r))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| vec![*e])?;
    let mut program = CoreProgram {
        version: draft.version,
        id: draft.id,
        label: draft.label,
        environment_id: draft.environment_id,
        event_kinds: draft.event_kinds,
        environment: draft.environment,
        agents: draft.agents,
        outputs: draft.outputs,
        rules,
        runtime: draft.runtime,
        requires: Vec::new(),
        judgments: draft.judgments,
    };
    program.requires = used_extensions(&program, registry);
    validate_schema(&program, registry).map_err(|errors| {
        errors
            .into_iter()
            .map(|e| DraftError {
                origin: e
                    .rule
                    .as_ref()
                    .and_then(|id| program.rules.iter().find(|r| &r.id == id))
                    .and_then(|r| r.origins.as_ref()?.rule.clone()),
                message: e.message,
                rule: e.rule,
                query: None,
            })
            .collect::<Vec<_>>()
    })?;
    Ok(program)
}

fn plan_rule(ctx: &infer::Context, draft: &DraftRule) -> Result<Rule, Box<DraftError>> {
    let (mut nodes, mut lets) = (Vec::new(), Vec::new());
    for q in &draft.queries {
        let root = plan_query(&q.query, &lets, &mut nodes).map_err(|message| {
            Box::new(DraftError {
                message,
                rule: Some(draft.id.clone()),
                query: Some(q.name.clone()),
                origin: draft
                    .origins
                    .as_ref()
                    .and_then(|o| o.lets.get(&q.name).cloned()),
            })
        })?;
        let result_type = infer::let_type(ctx, &draft.trigger, &lets, &nodes, root);
        lets.push(Let {
            name: q.name.clone(),
            root,
            result_type,
        });
    }
    Ok(Rule {
        id: draft.id.clone(),
        description: draft.description.clone(),
        trigger: draft.trigger.clone(),
        lets,
        nodes,
        check: draft.check.clone(),
        case: draft.case.clone(),
        emit: draft.emit.clone(),
        origins: draft.origins.clone(),
    })
}
