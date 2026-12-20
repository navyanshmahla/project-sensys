//! A validated `.sensys` program to core IR.
//!
//! Policies become rules on `tool_proposed`, emitting to the `decision`
//! output. A `LET` query becomes a `query::Query`, planned into operator
//! nodes. Source origins come from AST spans.
//!
//! `semantic.rs` has already resolved names and types; the checks here are
//! the query shapes it leaves to lowering.

use super::ast::*;
use super::lower::{
    binary, decision, default_runtime, duration_ns, exact, lower_fields, lower_runtime,
    lower_semantic_type, LowerError, LoweringContext,
};
use super::query::{
    aggregate, collect_aggregates, plan_query, Join, OrderKey, Query, Relation, SelectMode, Source,
};
use super::semantic::{SemanticModel, ValidatedProgram};
use crate::core_ir::ext::output::decision as decision_output;
use crate::core_ir::ext::Registry;
use crate::core_ir::ir::NodeId;
use crate::core_ir::ir::*;
use crate::core_ir::tools::{tool_event_kinds, tool_trigger, ToolStatus};
use crate::core_ir::validate::used_extensions;
use crate::logical_plan::ir::{PathRootIr, RuntimeDefaultsIr, ToolSchemaIr};
use crate::span::{excerpt, SourceSpan};
use std::collections::BTreeMap;

const DECISION: &str = "decision";

pub(crate) fn lower_core(
    validated: &ValidatedProgram,
    ctx: LoweringContext,
    source: &str,
) -> Result<CoreProgram, LowerError> {
    let ValidatedProgram { ast, model } = validated;
    let runtime = ast
        .runtime
        .as_ref()
        .map(lower_runtime)
        .transpose()?
        .unwrap_or_else(default_runtime);
    let tools = ast
        .tools
        .iter()
        .map(|t| {
            Ok(ToolSchemaIr {
                name: t.name.clone(),
                args: lower_fields(&t.args, model)?,
                result: lower_fields(&t.result, model)?,
            })
        })
        .collect::<Result<Vec<_>, LowerError>>()?;
    let mut event_kinds = tool_event_kinds(&tools);
    for tool in &ast.tools {
        for kind in &mut event_kinds {
            if let Some(variant) = kind.variants.iter_mut().find(|v| v.key == tool.name) {
                variant.origin = Some(origin(source, tool.span));
            }
        }
    }
    let environment = match &ast.env {
        Some(env) => lower_fields(&env.fields, model)?,
        None => Vec::new(),
    };
    let rules = ast
        .policies
        .iter()
        .map(|p| {
            Lowerer {
                model,
                source,
                policy: p,
                nodes: Vec::new(),
                lets: Vec::new(),
            }
            .rule(&runtime)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let literal = |d| LiteralIr::String(decision_output::value(d).into());
    let mut program = CoreProgram {
        version: CORE_IR_VERSION,
        id: ctx.policy_bundle_id,
        label: ctx.version,
        environment_id: ctx.environment_id,
        event_kinds,
        environment,
        agents: ast
            .agents
            .as_ref()
            .map(|a| a.agent_ids.clone())
            .unwrap_or_default(),
        outputs: vec![OutputDecl {
            name: DECISION.into(),
            kind: DECISION.into(),
            default: literal(runtime.unmatched_tool),
        }],
        rules,
        runtime: RuntimeSettings {
            max_lateness: runtime.max_lateness.clone(),
            malformed: BTreeMap::from([(DECISION.into(), literal(runtime.malformed_event))]),
        },
        requires: Vec::new(),
    };
    program.requires = used_extensions(&program, &Registry::builtin());
    Ok(program)
}

fn origin(source: &str, span: SourceSpan) -> Origin {
    Origin {
        file: None,
        line: span.line,
        column: span.column,
        text: excerpt(source, span),
    }
}

/// Lowers one policy; nodes are numbered in push order.
struct Lowerer<'a> {
    model: &'a SemanticModel,
    source: &'a str,
    policy: &'a PolicyAst,
    nodes: Vec<Node>,
    /// Lets lowered so far, with their types.
    lets: Vec<Let>,
}

impl Lowerer<'_> {
    fn error(&self, message: impl Into<String>, span: SourceSpan) -> LowerError {
        LowerError {
            message: message.into(),
            span,
        }
    }

    fn rule(mut self, runtime: &RuntimeDefaultsIr) -> Result<Rule, LowerError> {
        let p = self.policy;
        let filters = p
            .trigger
            .filters
            .iter()
            .map(|e| self.plain(e))
            .collect::<Result<_, _>>()?;
        for binding in &p.bindings {
            let ty = self
                .model
                .binding_types
                .get(&(p.id.clone(), binding.name.clone()))
                .ok_or_else(|| {
                    self.error(
                        format!("missing validated type for binding `{}`", binding.name),
                        binding.span,
                    )
                })?;
            let result_type = lower_semantic_type(ty);
            let root = self.query(&binding.query)?;
            self.lets.push(Let {
                name: binding.name.clone(),
                root,
                result_type,
            });
        }
        let check = p
            .requirements
            .iter()
            .map(|e| self.plain(e))
            .collect::<Result<_, _>>()?;
        let literal = |d| LiteralIr::String(decision_output::value(d).into());
        let effects = &p.effects;
        let origins = RuleOrigins {
            rule: Some(origin(self.source, p.span)),
            filters: p
                .trigger
                .filters
                .iter()
                .map(|f| origin(self.source, f.span))
                .collect(),
            checks: p
                .requirements
                .iter()
                .map(|r| origin(self.source, r.span))
                .collect(),
            lets: p
                .bindings
                .iter()
                .map(|b| (b.name.clone(), origin(self.source, b.span)))
                .collect(),
            pass: Some(origin(self.source, effects.on_pass_span)),
            fail: Some(origin(self.source, effects.on_fail_span)),
        };
        Ok(Rule {
            id: p.id.clone(),
            description: p.description.clone().unwrap_or_default(),
            trigger: tool_trigger(&p.trigger.tool, filters),
            lets: self.lets,
            nodes: self.nodes,
            check,
            case: Case {
                pass: literal(decision(effects.on_pass)),
                fail: literal(decision(effects.on_fail)),
                missing: literal(
                    effects
                        .on_missing
                        .map(decision)
                        .unwrap_or(runtime.missing_value),
                ),
                error: literal(
                    effects
                        .on_error
                        .map(decision)
                        .unwrap_or(runtime.evaluation_error),
                ),
            },
            emit: DECISION.into(),
            origins: Some(origins),
        })
    }

    fn query(&mut self, q: &QueryAst) -> Result<NodeId, LowerError> {
        let query = Query {
            mode: match q.select.mode {
                SelectModeAst::Scalar => SelectMode::Scalar,
                SelectModeAst::Latest => SelectMode::Latest,
                SelectModeAst::First => SelectMode::First,
                SelectModeAst::All => SelectMode::All,
                SelectModeAst::Distinct => SelectMode::Distinct,
            },
            value: self.expr(&q.select.value)?,
            from: self.relation(&q.from)?,
            joins: q
                .joins
                .iter()
                .map(|j| {
                    Ok(Join {
                        relation: self.relation(&j.relation)?,
                        on: self.expr(&j.on)?,
                    })
                })
                .collect::<Result<_, LowerError>>()?,
            filters: q
                .filters
                .iter()
                .map(|e| self.expr(e))
                .collect::<Result<_, _>>()?,
            window: q.temporal.as_ref().map(|t| self.window(t)).transpose()?,
            group_by: q
                .group_by
                .iter()
                .map(|e| self.expr(e))
                .collect::<Result<_, _>>()?,
            having: q.having.as_ref().map(|e| self.expr(e)).transpose()?,
            order_by: q
                .order_by
                .iter()
                .map(|o| {
                    Ok(OrderKey {
                        expr: self.expr(&o.expr)?,
                        direction: match o.direction {
                            OrderDirectionAst::Asc => OrderDirectionIr::Asc,
                            OrderDirectionAst::Desc => OrderDirectionIr::Desc,
                        },
                    })
                })
                .collect::<Result<_, LowerError>>()?,
        };
        plan_query(&query, &self.lets, &mut self.nodes).map_err(|m| self.error(m, q.span))
    }

    fn relation(&self, r: &RelationAst) -> Result<Relation, LowerError> {
        Ok(Relation {
            source: match &r.source {
                RelationSourceAst::ToolStream { tool, status } => Source::Tool {
                    tool: tool.clone(),
                    status: match status {
                        HistoricalStatusAst::Completed => ToolStatus::Completed,
                        HistoricalStatusAst::Failed => ToolStatus::Failed,
                        HistoricalStatusAst::Proposed => ToolStatus::Proposed,
                    },
                },
                RelationSourceAst::Binding { name } => Source::Let { name: name.clone() },
            },
            alias: r.alias.clone(),
            window: r.temporal.as_ref().map(|t| self.window(t)).transpose()?,
        })
    }

    fn window(&self, scope: &TemporalScopeAst) -> Result<Window, LowerError> {
        Ok(match scope {
            TemporalScopeAst::Before { anchor, .. } => Window::Before {
                anchor: self.plain(anchor)?,
            },
            TemporalScopeAst::WithinSteps { steps, .. } => Window::WithinSteps { steps: *steps },
            TemporalScopeAst::WithinDuration { literal, span } => Window::WithinDuration {
                nanoseconds: duration_ns(literal, *span)?,
            },
        })
    }

    /// An expression outside an aggregate stage.
    fn plain(&self, e: &ExprAst) -> Result<CoreExpr, LowerError> {
        let lowered = self.expr(e)?;
        let mut aggregates = Vec::new();
        collect_aggregates(&lowered, &mut aggregates);
        if !aggregates.is_empty() {
            return Err(self.error("aggregate used outside an aggregate query stage", e.span));
        }
        Ok(lowered)
    }

    fn expr(&self, e: &ExprAst) -> Result<CoreExpr, LowerError> {
        let boxed = |e: &ExprAst| self.expr(e).map(Box::new);
        Ok(match &e.kind {
            ExprKindAst::Literal(v) => CoreExpr::Literal {
                value: match v {
                    LiteralAst::String(s) => LiteralIr::String(s.clone()),
                    LiteralAst::Boolean(b) => LiteralIr::Boolean(*b),
                    LiteralAst::Null => LiteralIr::Null,
                    LiteralAst::Number(n) => LiteralIr::Number(exact(n, false, e.span)?),
                    LiteralAst::Percentage(n) => LiteralIr::Number(exact(n, true, e.span)?),
                    LiteralAst::Duration(d) => LiteralIr::Duration {
                        nanoseconds: duration_ns(d, e.span)?,
                    },
                },
            },
            ExprKindAst::Path(parts) => CoreExpr::Path {
                root: match self.model.path_roots.get(&e.id) {
                    Some(PathRootIr::Event) => PathRoot::Event,
                    Some(PathRootIr::Environment) => PathRoot::Environment,
                    Some(PathRootIr::Alias(n)) => PathRoot::Alias(n.clone()),
                    Some(PathRootIr::Binding(n)) => PathRoot::Let(n.clone()),
                    Some(PathRootIr::Variable(n)) => PathRoot::Variable(n.clone()),
                    None => return Err(self.error("unresolved path", e.span)),
                },
                segments: parts[1..].to_vec(),
            },
            ExprKindAst::Array(items) => CoreExpr::Array {
                items: items
                    .iter()
                    .map(|x| self.expr(x))
                    .collect::<Result<_, _>>()?,
            },
            ExprKindAst::Record(fields) => CoreExpr::Record {
                fields: fields
                    .iter()
                    .map(|(name, v)| {
                        Ok(RecordField {
                            name: name.clone(),
                            value: self.expr(v)?,
                        })
                    })
                    .collect::<Result<_, LowerError>>()?,
            },
            ExprKindAst::Unary { op, expr } => CoreExpr::Unary {
                op: match op {
                    UnaryOpAst::Not => UnaryOpIr::Not,
                    UnaryOpAst::Negate => UnaryOpIr::Negate,
                    UnaryOpAst::Positive => UnaryOpIr::Positive,
                    UnaryOpAst::Exists => UnaryOpIr::Exists,
                    UnaryOpAst::NotExists => UnaryOpIr::NotExists,
                },
                expr: boxed(expr)?,
            },
            ExprKindAst::Binary { op, left, right } => CoreExpr::Binary {
                op: binary(*op),
                left: boxed(left)?,
                right: boxed(right)?,
            },
            ExprKindAst::Aggregate { function, argument } => {
                let argument =
                    match argument {
                        Some(a) => Some(self.plain(a).map_err(|_| {
                            self.error("nested aggregates are not supported", e.span)
                        })?),
                        None => None,
                    };
                let name = match function {
                    AggregateAst::Count => "count",
                    AggregateAst::Sum => "sum",
                    AggregateAst::Min => "min",
                    AggregateAst::Max => "max",
                };
                aggregate(name, argument)
            }
            ExprKindAst::CollectionQuantifier {
                quantifier,
                variable,
                collection,
                predicate,
            } => CoreExpr::Quantifier {
                quantifier: match quantifier {
                    CollectionQuantifierAst::All => CollectionQuantifierIr::All,
                    CollectionQuantifierAst::Any => CollectionQuantifierIr::Any,
                    CollectionQuantifierAst::None => CollectionQuantifierIr::None,
                },
                variable: variable.clone(),
                collection: boxed(collection)?,
                predicate: boxed(predicate)?,
            },
        })
    }
}
