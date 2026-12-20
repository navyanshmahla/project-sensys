//! A validated `.sensys` program to core IR.
//!
//! Policies become rules on `tool_proposed`, emitting to the `decision`
//! output. A `LET` query becomes a `query::Query`, planned into operator
//! nodes. Source origins come from AST spans.
//!
//! `semantic.rs` has already resolved names and types; the checks here are
//! the query shapes it leaves to lowering.

use super::ast::*;
use super::query::{
    aggregate, collect_aggregates, plan_query, Join, OrderKey, Query, Relation, SelectMode, Source,
};
use super::semantic::{SemanticModel, ValidatedProgram};
use crate::core_ir::ext::output::decision as decision_output;
use crate::core_ir::ext::Registry;
use crate::core_ir::infer;
use crate::core_ir::ir::NodeId;
use crate::core_ir::ir::*;
use crate::core_ir::tools::{tool_event_kinds, tool_trigger, ToolStatus};
use crate::core_ir::validate::used_extensions;
use crate::logical_plan::ir::{PathRootIr, RuntimeDefaultsIr, ToolSchemaIr};
use crate::span::{excerpt, SourceSpan};
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Zero};
use std::collections::BTreeMap;
use std::fmt;

const DECISION: &str = "decision";

#[derive(Debug, Clone, PartialEq)]
pub struct LoweringContext {
    pub policy_bundle_id: String,
    pub version: String,
    pub environment_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LowerError {
    pub message: String,
    pub span: crate::span::SourceSpan,
}
impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at {:?}", self.message, self.span)
    }
}
impl std::error::Error for LowerError {}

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
                event_kinds: &event_kinds,
                environment: &environment,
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
    event_kinds: &'a [EventKindDecl],
    environment: &'a [FieldSchemaIr],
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
        let trigger = tool_trigger(&p.trigger.tool, filters);
        let registry = Registry::builtin();
        let ctx = infer::Context {
            event_kinds: self.event_kinds,
            environment: self.environment,
            registry: &registry,
        };
        for binding in &p.bindings {
            let root = self.query(&binding.query)?;
            let result_type = infer::let_type(&ctx, &trigger, &self.lets, &self.nodes, root);
            #[cfg(test)]
            if let Some(ty) = self.model.binding_types.get(&(p.id.clone(), binding.name.clone())) {
                let expected = lower_semantic_type(ty);
                assert!(
                    tests::same_type(&result_type, &expected, ""),
                    "let `{}`: inferred {result_type:?}\nsemantic {expected:?}",
                    binding.name
                );
            }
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
            trigger,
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

    fn plain(&self, e: &ExprAst) -> Result<CoreExpr, LowerError> {
        plain(self.model, e)
    }

    fn expr(&self, e: &ExprAst) -> Result<CoreExpr, LowerError> {
        expr(self.model, e)
    }
}

/// An expression outside an aggregate stage.
fn plain(model: &SemanticModel, e: &ExprAst) -> Result<CoreExpr, LowerError> {
    let lowered = expr(model, e)?;
    let mut aggregates = Vec::new();
    collect_aggregates(&lowered, &mut aggregates);
    if !aggregates.is_empty() {
        return Err(LowerError {
            message: "aggregate used outside an aggregate query stage".into(),
            span: e.span,
        });
    }
    Ok(lowered)
}

fn expr(model: &SemanticModel, e: &ExprAst) -> Result<CoreExpr, LowerError> {
    let boxed = |e: &ExprAst| expr(model, e).map(Box::new);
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
            root: match model.path_roots.get(&e.id) {
                Some(PathRootIr::Event) => PathRoot::Event,
                Some(PathRootIr::Environment) => PathRoot::Environment,
                Some(PathRootIr::Alias(n)) => PathRoot::Alias(n.clone()),
                Some(PathRootIr::Binding(n)) => PathRoot::Let(n.clone()),
                Some(PathRootIr::Variable(n)) => PathRoot::Variable(n.clone()),
                None => {
                    return Err(LowerError {
                        message: "unresolved path".into(),
                        span: e.span,
                    })
                }
            },
            segments: parts[1..].to_vec(),
        },
        ExprKindAst::Array(items) => CoreExpr::Array {
            items: items
                .iter()
                .map(|x| expr(model, x))
                .collect::<Result<_, _>>()?,
        },
        ExprKindAst::Record(fields) => CoreExpr::Record {
            fields: fields
                .iter()
                .map(|(name, v)| {
                    Ok(RecordField {
                        name: name.clone(),
                        value: expr(model, v)?,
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
            let argument = match argument {
                Some(a) => Some(plain(model, a).map_err(|_| LowerError {
                    message: "nested aggregates are not supported".into(),
                    span: e.span,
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

fn exact(
    text: &str,
    percent: bool,
    span: crate::span::SourceSpan,
) -> Result<ExactNumberIr, LowerError> {
    let mut pieces = text.split('.');
    let whole = pieces.next().unwrap_or("0");
    let fraction = pieces.next();
    if pieces.next().is_some() {
        return Err(LowerError {
            message: "malformed exact number".into(),
            span,
        });
    }
    let (mut numerator, mut denominator) = if let Some(frac) = fraction {
        let digits = format!("{whole}{frac}");
        (
            digits.parse::<BigInt>().map_err(|_| LowerError {
                message: "malformed exact number".into(),
                span,
            })?,
            BigInt::from(10u8).pow(frac.len() as u32),
        )
    } else {
        (
            whole.parse::<BigInt>().map_err(|_| LowerError {
                message: "malformed exact number".into(),
                span,
            })?,
            BigInt::one(),
        )
    };
    if percent {
        denominator *= 100;
    }
    if numerator.is_zero() {
        denominator = BigInt::one();
    } else {
        let gcd = numerator.gcd(&denominator);
        numerator /= gcd.clone();
        denominator /= gcd;
    }
    Ok(ExactNumberIr {
        numerator: numerator.to_string(),
        denominator: denominator.to_string(),
    })
}
/// Exact nanoseconds for `<digits>[.<digits>]<unit>`. A fraction is allowed
/// only when the result is a whole number of nanoseconds (`1.5s`, not `1.5ns`).
fn duration_ns(text: &str, span: crate::span::SourceSpan) -> Result<String, LowerError> {
    let invalid = || LowerError {
        message: format!("invalid duration `{text}`"),
        span,
    };
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .ok_or_else(invalid)?;
    let factor = match &text[split..] {
        "ns" => BigInt::from(1u8),
        "us" => BigInt::from(1_000u64),
        "ms" => BigInt::from(1_000_000u64),
        "s" => BigInt::from(1_000_000_000u64),
        "m" => BigInt::from(60_000_000_000u64),
        "h" => BigInt::from(3_600_000_000_000u64),
        "d" => BigInt::from(86_400_000_000_000u64),
        _ => return Err(invalid()),
    };
    let (whole, fraction) = text[..split]
        .split_once('.')
        .unwrap_or((&text[..split], ""));
    if whole.is_empty() || fraction.contains('.') {
        return Err(invalid());
    }
    let digits = format!("{whole}{fraction}")
        .parse::<BigInt>()
        .map_err(|_| invalid())?;
    let (nanoseconds, remainder) =
        (digits * factor).div_rem(&BigInt::from(10u8).pow(fraction.len() as u32));
    if !remainder.is_zero() {
        return Err(LowerError {
            message: format!("duration `{text}` is not a whole number of nanoseconds"),
            span,
        });
    }
    Ok(nanoseconds.to_string())
}
fn lower_fields(
    fields: &[FieldDeclAst],
    model: &SemanticModel,
) -> Result<Vec<FieldSchemaIr>, LowerError> {
    fields
        .iter()
        .map(|f| {
            let t = lower_type(&f.ty, model)?;
            Ok(FieldSchemaIr {
                name: f.name.clone(),
                ty: if f.optional {
                    TypeIr::Optional { inner: Box::new(t) }
                } else {
                    t
                },
                optional: f.optional,
                // A constant, checked by `semantic.rs`.
                default: f.default.as_ref().map(|d| plain(model, d)).transpose()?,
            })
        })
        .collect()
}
fn lower_type(t: &TypeAst, model: &SemanticModel) -> Result<TypeIr, LowerError> {
    Ok(match t {
        TypeAst::String(_) => TypeIr::String,
        TypeAst::Number(_) => TypeIr::Number,
        TypeAst::Boolean(_) => TypeIr::Boolean,
        TypeAst::Timestamp(_) => TypeIr::Timestamp,
        TypeAst::Duration(_) => TypeIr::Duration,
        TypeAst::Null(_) => TypeIr::Null,
        TypeAst::Any(_) => TypeIr::Any,
        TypeAst::Array(i, _) => TypeIr::Array {
            items: Box::new(lower_type(i, model)?),
        },
        TypeAst::Object(f, _) => TypeIr::Object {
            fields: lower_fields(f, model)?,
        },
    })
}
#[cfg(test)]
fn lower_semantic_type(t: &super::semantic::SemanticType) -> TypeIr {
    use super::semantic::SemanticType;
    match t {
        SemanticType::String => TypeIr::String,
        SemanticType::Number => TypeIr::Number,
        SemanticType::Boolean => TypeIr::Boolean,
        SemanticType::Timestamp => TypeIr::Timestamp,
        SemanticType::Duration => TypeIr::Duration,
        SemanticType::Null => TypeIr::Null,
        SemanticType::Any => TypeIr::Any,
        SemanticType::Optional(x) => TypeIr::Optional {
            inner: Box::new(lower_semantic_type(x)),
        },
        SemanticType::Array(x) => TypeIr::Array {
            items: Box::new(lower_semantic_type(x)),
        },
        SemanticType::Object(fields) => TypeIr::Object {
            fields: fields
                .iter()
                .map(|(n, t)| FieldSchemaIr {
                    name: n.clone(),
                    ty: lower_semantic_type(t),
                    optional: matches!(t, SemanticType::Optional(_)),
                    default: None,
                })
                .collect(),
        },
    }
}
fn lower_runtime(r: &RuntimeDeclAst) -> Result<RuntimeDefaultsIr, LowerError> {
    Ok(RuntimeDefaultsIr {
        unmatched_tool: decision(r.unmatched_tool),
        malformed_event: decision(r.malformed_event),
        missing_value: decision(r.missing_value),
        evaluation_error: decision(r.evaluation_error),
        max_lateness: r
            .max_lateness
            .as_deref()
            .map(|d| duration_ns(d, r.span))
            .transpose()?,
    })
}
fn default_runtime() -> RuntimeDefaultsIr {
    RuntimeDefaultsIr {
        unmatched_tool: DecisionIr::Block,
        malformed_event: DecisionIr::Block,
        missing_value: DecisionIr::Block,
        evaluation_error: DecisionIr::Block,
        max_lateness: None,
    }
}
fn decision(e: EffectAst) -> DecisionIr {
    match e {
        EffectAst::Allow => DecisionIr::Allow,
        EffectAst::Warn => DecisionIr::Warn,
        EffectAst::RequireHumanApproval => DecisionIr::RequireHumanApproval,
        EffectAst::Block => DecisionIr::Block,
    }
}
fn binary(o: BinaryOpAst) -> BinaryOpIr {
    match o {
        BinaryOpAst::Add => BinaryOpIr::Add,
        BinaryOpAst::Subtract => BinaryOpIr::Subtract,
        BinaryOpAst::Multiply => BinaryOpIr::Multiply,
        BinaryOpAst::Divide => BinaryOpIr::Divide,
        BinaryOpAst::Eq => BinaryOpIr::Eq,
        BinaryOpAst::Neq => BinaryOpIr::Neq,
        BinaryOpAst::Gt => BinaryOpIr::Gt,
        BinaryOpAst::Gte => BinaryOpIr::Gte,
        BinaryOpAst::Lt => BinaryOpIr::Lt,
        BinaryOpAst::Lte => BinaryOpIr::Lte,
        BinaryOpAst::And => BinaryOpIr::And,
        BinaryOpAst::Or => BinaryOpIr::Or,
        BinaryOpAst::In => BinaryOpIr::In,
        BinaryOpAst::NotIn => BinaryOpIr::NotIn,
    }
}

#[cfg(test)]
mod tests {
    use crate::core_ir::ir::TypeIr;

    /// Inferred and semantic let types agree, apart from what the core tool
    /// rows say more precisely: they also have `tool` and `status`, and
    /// `metadata.agent_id`/`run_id` are optional. Field order is not
    /// compared.
    pub(super) fn same_type(inferred: &TypeIr, semantic: &TypeIr, field: &str) -> bool {
        let loose = matches!(field, "agent_id" | "run_id");
        match (inferred, semantic) {
            (TypeIr::Optional { inner }, other) if loose && !matches!(other, TypeIr::Optional { .. }) => {
                same_type(inner, other, field)
            }
            (TypeIr::Optional { inner: a }, TypeIr::Optional { inner: b }) => same_type(a, b, field),
            (TypeIr::Array { items: a }, TypeIr::Array { items: b }) => same_type(a, b, field),
            (TypeIr::Object { fields: a }, TypeIr::Object { fields: b }) => {
                let row = b.iter().any(|f| f.name == "tool_call_id");
                a.iter().all(|f| {
                    b.iter().any(|g| g.name == f.name && same_type(&f.ty, &g.ty, &f.name))
                        || (row && matches!(f.name.as_str(), "tool" | "status"))
                }) && b.iter().all(|g| a.iter().any(|f| f.name == g.name))
            }
            (a, b) => a == b,
        }
    }
}
