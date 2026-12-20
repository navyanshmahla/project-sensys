//! A validated `.sensys` program to core IR.
//!
//! Policies become rules on `tool_proposed`, emitting to the `decision`
//! output. A `LET` query becomes operator nodes, in this order: scans (with
//! their window) and joins, `WHERE` filters, the aggregate, `HAVING`, the sort
//! (explicit keys, then stable tie-breakers or group keys), `LIMIT 1` for
//! `LATEST`/`FIRST`, the projection, `DISTINCT`, and the materialize that
//! gives the let its cardinality. Source origins come from AST spans.
//!
//! `semantic.rs` has already resolved names and types; the checks here are
//! the query shapes it leaves to lowering.

use super::ast::*;
use super::lower::{
    binary, decision, default_runtime, duration_ns, exact, lower_fields, lower_runtime,
    lower_semantic_type, LowerError, LoweringContext,
};
use super::semantic::{SemanticModel, ValidatedProgram};
use crate::core_ir::ext::output::decision as decision_output;
use crate::core_ir::ext::Registry;
use crate::core_ir::ir::NodeId;
use crate::core_ir::ir::*;
use crate::core_ir::tools::{tool_event_kinds, tool_scan, tool_trigger, ToolStatus};
use crate::core_ir::validate::used_extensions;
use crate::logical_plan::ir::{PathRootIr, RuntimeDefaultsIr, ToolSchemaIr};
use crate::span::{excerpt, SourceSpan};
use std::collections::BTreeMap;

const DECISION: &str = "decision";

/// Aggregates are lowered first as calls to these placeholder names, so
/// query expressions compare structurally (group keys, repeated aggregates);
/// the aggregate stage then replaces them with slots. `@` keeps them apart
/// from real functions.
const AGGREGATES: [(AggregateAst, &str); 4] = [
    (AggregateAst::Count, "@count"),
    (AggregateAst::Sum, "@sum"),
    (AggregateAst::Min, "@min"),
    (AggregateAst::Max, "@max"),
];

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

    fn push(&mut self, op: Op) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(Node { id, op });
        id
    }

    fn query(&mut self, q: &QueryAst) -> Result<NodeId, LowerError> {
        self.check_shape(q)?;
        let raw = std::iter::once(&q.from).chain(q.joins.iter().map(|j| &j.relation));
        if q.temporal.is_some()
            && !raw
                .clone()
                .any(|r| matches!(r.source, RelationSourceAst::ToolStream { .. }))
        {
            return Err(self.error(
                "query-level temporal scope has no raw tool stream to constrain",
                q.span,
            ));
        }
        let mut root = self.relation(&q.from, q.temporal.as_ref())?;
        for join in &q.joins {
            let right = self.relation(&join.relation, q.temporal.as_ref())?;
            let predicate = self.plain(&join.on)?;
            root = self.push(Op::Join {
                left: root,
                right,
                predicate,
            });
        }
        for filter in &q.filters {
            let predicate = self.plain(filter)?;
            root = self.push(Op::Filter {
                input: root,
                predicate,
            });
        }

        let groups: Vec<CoreExpr> = q
            .group_by
            .iter()
            .map(|e| self.plain(e))
            .collect::<Result<_, _>>()?;
        let select = self.expr(&q.select.value)?;
        let having = q.having.as_ref().map(|e| self.expr(e)).transpose()?;
        let order: Vec<(CoreExpr, OrderDirectionIr)> = q
            .order_by
            .iter()
            .map(|o| Ok((self.expr(&o.expr)?, direction(o.direction))))
            .collect::<Result<_, LowerError>>()?;
        let mut aggregates: Vec<(String, Option<CoreExpr>)> = Vec::new();
        for e in std::iter::once(&select)
            .chain(having.iter())
            .chain(order.iter().map(|(e, _)| e))
        {
            collect_aggregates(e, &mut aggregates);
        }
        let aggregating = !groups.is_empty() || !aggregates.is_empty();
        let post = |e: &CoreExpr, span: SourceSpan| -> Result<CoreExpr, LowerError> {
            if aggregating {
                post_aggregate(e, &groups, &aggregates)
                    .map_err(|message| LowerError { message, span })
            } else {
                Ok(e.clone())
            }
        };
        if aggregating {
            let keys = groups
                .iter()
                .enumerate()
                .map(|(i, e)| GroupKey {
                    slot: i as u32,
                    expr: e.clone(),
                })
                .collect();
            let calls = aggregates
                .iter()
                .enumerate()
                .map(|(i, (name, argument))| AggregateCall {
                    slot: i as u32,
                    function: name.trim_start_matches('@').into(),
                    argument: argument.clone(),
                })
                .collect();
            root = self.push(Op::Aggregate {
                input: root,
                keys,
                aggregates: calls,
            });
        }
        if let (Some(having), Some(ast)) = (&having, &q.having) {
            let predicate = post(having, ast.span)?;
            root = self.push(Op::Filter {
                input: root,
                predicate,
            });
        }

        let mut keys = Vec::new();
        for ((e, dir), ast) in order.iter().zip(&q.order_by) {
            keys.push(SortKey {
                key: SortKeyKind::Expr {
                    expr: post(e, ast.span)?,
                },
                direction: *dir,
            });
        }
        if groups.is_empty() {
            if !aggregating {
                let dir = if q.select.mode == SelectModeAst::Latest {
                    OrderDirectionIr::Desc
                } else {
                    OrderDirectionIr::Asc
                };
                for r in std::iter::once(&q.from).chain(q.joins.iter().map(|j| &j.relation)) {
                    let alias = r.alias.clone();
                    match r.source {
                        RelationSourceAst::ToolStream { .. } => {
                            keys.push(SortKey {
                                key: SortKeyKind::EventStep {
                                    alias: alias.clone(),
                                },
                                direction: dir,
                            });
                            keys.push(SortKey {
                                key: SortKeyKind::EventId { alias },
                                direction: OrderDirectionIr::Asc,
                            });
                        }
                        RelationSourceAst::Binding { .. } => {
                            keys.push(SortKey {
                                key: SortKeyKind::Position { alias },
                                direction: dir,
                            });
                        }
                    }
                }
            }
        } else {
            for slot in 0..groups.len() as u32 {
                let key = SortKeyKind::Expr {
                    expr: CoreExpr::GroupKey { slot },
                };
                if !keys.iter().any(|k| k.key == key) {
                    keys.push(SortKey {
                        key,
                        direction: OrderDirectionIr::Asc,
                    });
                }
            }
        }
        if !keys.is_empty() {
            root = self.push(Op::Sort { input: root, keys });
        }
        if matches!(q.select.mode, SelectModeAst::Latest | SelectModeAst::First) {
            root = self.push(Op::Limit {
                input: root,
                count: 1,
            });
        }
        let expr = post(&select, q.select.span)?;
        root = self.push(Op::Project { input: root, expr });
        if q.select.mode == SelectModeAst::Distinct {
            root = self.push(Op::Distinct { input: root });
        }
        let mode = match q.select.mode {
            SelectModeAst::Scalar => Cardinality::Scalar,
            SelectModeAst::Latest | SelectModeAst::First => Cardinality::OptionalSingle,
            SelectModeAst::All | SelectModeAst::Distinct => Cardinality::Array,
        };
        Ok(self.push(Op::Materialize { input: root, mode }))
    }

    /// Select modes and the aggregation they allow.
    fn check_shape(&self, q: &QueryAst) -> Result<(), LowerError> {
        let has_aggregate = has_aggregate(&q.select.value)
            || q.having.as_ref().is_some_and(has_aggregate)
            || q.order_by.iter().any(|k| has_aggregate(&k.expr));
        let grouped = !q.group_by.is_empty();
        let message = match q.select.mode {
            SelectModeAst::Scalar if !has_aggregate || grouped => {
                Some("scalar SELECT requires a global aggregate without GROUP BY")
            }
            SelectModeAst::Latest
                if !matches!(q.from.source, RelationSourceAst::ToolStream { .. })
                    || grouped
                    || has_aggregate
                    || !q.order_by.is_empty() =>
            {
                Some("LATEST requires an ungrouped raw primary stream without explicit ordering")
            }
            SelectModeAst::First | SelectModeAst::All if has_aggregate && !grouped => {
                Some("a global aggregate requires scalar SELECT")
            }
            SelectModeAst::Distinct if has_aggregate || grouped => {
                Some("DISTINCT cannot be grouped or aggregated")
            }
            _ if q.having.is_some() && !has_aggregate && !grouped => {
                Some("HAVING requires grouping or aggregation")
            }
            _ => None,
        };
        match message {
            Some(m) => Err(self.error(m, q.span)),
            None => Ok(()),
        }
    }

    fn relation(
        &mut self,
        r: &RelationAst,
        query_scope: Option<&TemporalScopeAst>,
    ) -> Result<NodeId, LowerError> {
        match &r.source {
            RelationSourceAst::ToolStream { tool, status } => {
                let status = match status {
                    HistoricalStatusAst::Completed => ToolStatus::Completed,
                    HistoricalStatusAst::Failed => ToolStatus::Failed,
                    HistoricalStatusAst::Proposed => {
                        return Err(self.error("PROPOSED relation survived validation", r.span))
                    }
                };
                let window = r
                    .temporal
                    .as_ref()
                    .or(query_scope)
                    .map(|s| self.window(s))
                    .transpose()?;
                Ok(self.push(tool_scan(tool, status, &r.alias, window)))
            }
            RelationSourceAst::Binding { name } => {
                if r.temporal.is_some() {
                    return Err(self.error(
                        format!("binding relation `{name}` cannot have a temporal scope"),
                        r.span,
                    ));
                }
                let Some(known) = self.lets.iter().find(|l| &l.name == name) else {
                    return Err(self.error(format!("unknown or forward binding `{name}`"), r.span));
                };
                if !matches!(known.result_type, TypeIr::Array { .. }) {
                    return Err(
                        self.error(format!("binding `{name}` is not relation-valued"), r.span)
                    );
                }
                Ok(self.push(Op::LetRef {
                    name: name.clone(),
                    alias: r.alias.clone(),
                }))
            }
        }
    }

    fn window(&self, scope: &TemporalScopeAst) -> Result<Window, LowerError> {
        Ok(match scope {
            TemporalScopeAst::Before { anchor, span } => {
                let anchor = self.plain(anchor)?;
                let step = CoreExpr::Path {
                    root: PathRoot::Event,
                    segments: vec!["step".into()],
                };
                if anchor != step {
                    return Err(self.error("BEFORE anchor must be exactly `event.step`", *span));
                }
                Window::Before { anchor }
            }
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
                let name = AGGREGATES
                    .iter()
                    .find(|(f, _)| f == function)
                    .map(|(_, n)| *n)
                    .unwrap_or("@count");
                let args = match argument {
                    Some(a) => {
                        let a = self.plain(a).map_err(|_| {
                            self.error("nested aggregates are not supported", e.span)
                        })?;
                        vec![a]
                    }
                    None => Vec::new(),
                };
                CoreExpr::Call {
                    function: name.into(),
                    args,
                }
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

fn direction(d: OrderDirectionAst) -> OrderDirectionIr {
    match d {
        OrderDirectionAst::Asc => OrderDirectionIr::Asc,
        OrderDirectionAst::Desc => OrderDirectionIr::Desc,
    }
}

fn has_aggregate(e: &ExprAst) -> bool {
    match &e.kind {
        ExprKindAst::Aggregate { .. } => true,
        ExprKindAst::Literal(_) | ExprKindAst::Path(_) => false,
        ExprKindAst::Array(items) => items.iter().any(has_aggregate),
        ExprKindAst::Record(fields) => fields.iter().any(|(_, v)| has_aggregate(v)),
        ExprKindAst::Unary { expr, .. } => has_aggregate(expr),
        ExprKindAst::Binary { left, right, .. } => has_aggregate(left) || has_aggregate(right),
        ExprKindAst::CollectionQuantifier {
            collection,
            predicate,
            ..
        } => has_aggregate(collection) || has_aggregate(predicate),
    }
}

fn is_aggregate(function: &str) -> bool {
    AGGREGATES.iter().any(|(_, n)| *n == function)
}

/// Distinct aggregate placeholders, in first-seen order: their slots.
fn collect_aggregates(e: &CoreExpr, out: &mut Vec<(String, Option<CoreExpr>)>) {
    if let CoreExpr::Call { function, args } = e {
        if is_aggregate(function) {
            let entry = (function.clone(), args.first().cloned());
            if !out.contains(&entry) {
                out.push(entry);
            }
            return;
        }
    }
    for child in e.children() {
        collect_aggregates(child, out);
    }
}

/// An expression after the aggregate stage: group keys and aggregates become
/// slots; rows are gone, so an alias path is an error.
fn post_aggregate(
    e: &CoreExpr,
    groups: &[CoreExpr],
    aggregates: &[(String, Option<CoreExpr>)],
) -> Result<CoreExpr, String> {
    if let Some(slot) = groups.iter().position(|g| g == e) {
        return Ok(CoreExpr::GroupKey { slot: slot as u32 });
    }
    let go = |e: &CoreExpr| post_aggregate(e, groups, aggregates);
    let boxed = |e: &CoreExpr| go(e).map(Box::new);
    Ok(match e {
        CoreExpr::Call { function, args } if is_aggregate(function) => {
            let entry = (function.clone(), args.first().cloned());
            let slot = aggregates
                .iter()
                .position(|a| *a == entry)
                .ok_or("aggregate slot was not collected")?;
            CoreExpr::AggregateValue { slot: slot as u32 }
        }
        CoreExpr::Path {
            root: PathRoot::Alias(name),
            ..
        } => {
            return Err(format!(
                "post-aggregate alias `{name}` must be represented by a GROUP BY slot"
            ))
        }
        CoreExpr::Literal { .. }
        | CoreExpr::Path { .. }
        | CoreExpr::GroupKey { .. }
        | CoreExpr::AggregateValue { .. } => e.clone(),
        CoreExpr::Array { items } => CoreExpr::Array {
            items: items.iter().map(go).collect::<Result<_, _>>()?,
        },
        CoreExpr::Record { fields } => CoreExpr::Record {
            fields: fields
                .iter()
                .map(|f| {
                    Ok(RecordField {
                        name: f.name.clone(),
                        value: go(&f.value)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        },
        CoreExpr::Unary { op, expr } => CoreExpr::Unary {
            op: *op,
            expr: boxed(expr)?,
        },
        CoreExpr::Binary { op, left, right } => CoreExpr::Binary {
            op: *op,
            left: boxed(left)?,
            right: boxed(right)?,
        },
        CoreExpr::Quantifier {
            quantifier,
            variable,
            collection,
            predicate,
        } => CoreExpr::Quantifier {
            quantifier: *quantifier,
            variable: variable.clone(),
            collection: boxed(collection)?,
            predicate: boxed(predicate)?,
        },
        CoreExpr::Call { function, args } => CoreExpr::Call {
            function: function.clone(),
            args: args.iter().map(go).collect::<Result<_, _>>()?,
        },
    })
}
