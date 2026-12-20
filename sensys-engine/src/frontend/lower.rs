use super::ast::*;
use super::semantic::{SemanticModel, SemanticType, ValidatedProgram};
use crate::policy_ir::*;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Zero};
use std::fmt;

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

pub fn lower_sensys(
    validated: ValidatedProgram,
    ctx: LoweringContext,
) -> Result<CompiledPolicyProgramIr, LowerError> {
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
                args: lower_fields(&t.args, &model)?,
                result: lower_fields(&t.result, &model)?,
            })
        })
        .collect::<Result<Vec<_>, LowerError>>()?;
    let environment = ast
        .env
        .as_ref()
        .map(|e| lower_fields(&e.fields, &model).map(|fields| EnvironmentSchemaIr { fields }))
        .transpose()?;
    let agents = ast
        .agents
        .as_ref()
        .map(|a| a.agent_ids.clone())
        .unwrap_or_default();
    let mut policies = Vec::new();
    for policy in &ast.policies {
        policies.push(lower_policy(policy, &runtime, &model)?);
    }
    Ok(CompiledPolicyProgramIr {
        ir_version: POLICY_IR_VERSION,
        tool_registry: tools,
        environment,
        agents,
        runtime,
        bundle: PolicyBundleIr {
            policy_bundle_id: ctx.policy_bundle_id,
            version: ctx.version,
            environment_id: ctx.environment_id,
            policies,
        },
    })
}

fn lower_policy(
    policy: &PolicyAst,
    runtime: &RuntimeDefaultsIr,
    model: &SemanticModel,
) -> Result<PolicyRuleIr, LowerError> {
    let trigger = TriggerIr {
        tool: policy.trigger.tool.clone(),
        filters: policy
            .trigger
            .filters
            .iter()
            .map(|e| lower_expr(e, model))
            .collect::<Result<_, _>>()?,
    };
    let mut bindings = Vec::new();
    for binding in &policy.bindings {
        let ty = model
            .binding_types
            .get(&(policy.id.clone(), binding.name.clone()))
            .ok_or_else(|| LowerError {
                message: format!("missing validated type for binding `{}`", binding.name),
                span: binding.span,
            })?;
        bindings.push(BindingIr {
            name: binding.name.clone(),
            query: lower_query(&binding.query, model)?,
            result_type: lower_semantic_type(ty),
        });
    }
    Ok(PolicyRuleIr {
        policy_id: policy.id.clone(),
        description: policy.description.clone().unwrap_or_default(),
        trigger,
        bindings,
        requirements: policy
            .requirements
            .iter()
            .map(|e| lower_expr(e, model))
            .collect::<Result<_, _>>()?,
        effects: EffectsIr {
            on_pass: decision(policy.effects.on_pass),
            on_fail: decision(policy.effects.on_fail),
            on_missing: policy
                .effects
                .on_missing
                .map(decision)
                .unwrap_or(runtime.missing_value),
            on_error: policy
                .effects
                .on_error
                .map(decision)
                .unwrap_or(runtime.evaluation_error),
        },
    })
}

fn lower_query(query: &QueryAst, model: &SemanticModel) -> Result<QueryIr, LowerError> {
    let mut stable = Vec::new();
    let direction = if query.select.mode == SelectModeAst::Latest {
        OrderDirectionIr::Desc
    } else {
        OrderDirectionIr::Asc
    };
    add_stable(&mut stable, &query.from, direction);
    for join in &query.joins {
        add_stable(&mut stable, &join.relation, direction);
    }
    Ok(QueryIr {
        select: SelectIr {
            mode: select_mode(query.select.mode),
            value: lower_expr(&query.select.value, model)?,
        },
        from: lower_relation(&query.from, model)?,
        joins: query
            .joins
            .iter()
            .map(|j| {
                Ok(JoinIr {
                    relation: lower_relation(&j.relation, model)?,
                    on: lower_expr(&j.on, model)?,
                })
            })
            .collect::<Result<_, LowerError>>()?,
        filters: query
            .filters
            .iter()
            .map(|e| lower_expr(e, model))
            .collect::<Result<_, _>>()?,
        temporal: query
            .temporal
            .as_ref()
            .map(|t| lower_temporal(t, model))
            .transpose()?,
        group_by: query
            .group_by
            .iter()
            .map(|e| lower_expr(e, model))
            .collect::<Result<_, _>>()?,
        having: query
            .having
            .as_ref()
            .map(|e| lower_expr(e, model))
            .transpose()?,
        order_by: query
            .order_by
            .iter()
            .map(|o| {
                Ok(OrderKeyIr {
                    expr: lower_expr(&o.expr, model)?,
                    direction: match o.direction {
                        OrderDirectionAst::Asc => OrderDirectionIr::Asc,
                        OrderDirectionAst::Desc => OrderDirectionIr::Desc,
                    },
                })
            })
            .collect::<Result<_, LowerError>>()?,
        stable_tie_breakers: stable,
    })
}

fn add_stable(
    out: &mut Vec<StableOrderKeyIr>,
    relation: &RelationAst,
    direction: OrderDirectionIr,
) {
    match relation.source {
        RelationSourceAst::ToolStream { .. } => {
            out.push(StableOrderKeyIr {
                alias: relation.alias.clone(),
                key: StableKeyIr::Step,
                direction,
            });
            out.push(StableOrderKeyIr {
                alias: relation.alias.clone(),
                key: StableKeyIr::ToolCallId,
                direction: OrderDirectionIr::Asc,
            });
        }
        RelationSourceAst::Binding { .. } => out.push(StableOrderKeyIr {
            alias: relation.alias.clone(),
            key: StableKeyIr::BindingPosition,
            direction,
        }),
    }
}
fn lower_relation(r: &RelationAst, model: &SemanticModel) -> Result<RelationIr, LowerError> {
    let source = match &r.source {
        RelationSourceAst::Binding { name } => RelationSourceIr::Binding { name: name.clone() },
        RelationSourceAst::ToolStream { tool, status } => RelationSourceIr::ToolStream {
            tool: tool.clone(),
            status: match status {
                HistoricalStatusAst::Completed => HistoricalStatusIr::Completed,
                HistoricalStatusAst::Failed => HistoricalStatusIr::Failed,
                HistoricalStatusAst::Proposed => {
                    return Err(LowerError {
                        message: "PROPOSED relation survived validation".into(),
                        span: r.span,
                    })
                }
            },
        },
    };
    Ok(RelationIr {
        source,
        alias: r.alias.clone(),
        temporal: r
            .temporal
            .as_ref()
            .map(|scope| lower_temporal(scope, model))
            .transpose()?,
    })
}
fn lower_temporal(
    t: &TemporalScopeAst,
    model: &SemanticModel,
) -> Result<TemporalScopeIr, LowerError> {
    match t {
        TemporalScopeAst::Before { anchor, .. } => Ok(TemporalScopeIr::Before {
            anchor: lower_expr(anchor, model)?,
        }),
        TemporalScopeAst::WithinSteps { steps, .. } => {
            Ok(TemporalScopeIr::WithinSteps { steps: *steps })
        }
        TemporalScopeAst::WithinDuration { literal, span } => Ok(TemporalScopeIr::WithinDuration {
            nanoseconds: duration_ns(literal, *span)?,
        }),
    }
}

fn lower_expr(e: &ExprAst, model: &SemanticModel) -> Result<ExprIr, LowerError> {
    Ok(match &e.kind {
        ExprKindAst::Literal(v) => ExprIr::Literal {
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
        ExprKindAst::Path(parts) => ExprIr::Path {
            root: model
                .path_roots
                .get(&e.id)
                .cloned()
                .ok_or_else(|| LowerError {
                    message: "unresolved path".into(),
                    span: e.span,
                })?,
            segments: parts[1..].to_vec(),
        },
        ExprKindAst::Array(items) => ExprIr::Array {
            items: items
                .iter()
                .map(|x| lower_expr(x, model))
                .collect::<Result<_, _>>()?,
        },
        ExprKindAst::Record(fields) => ExprIr::Record {
            fields: fields
                .iter()
                .map(|(n, v)| {
                    Ok(RecordFieldIr {
                        name: n.clone(),
                        value: lower_expr(v, model)?,
                    })
                })
                .collect::<Result<_, LowerError>>()?,
        },
        ExprKindAst::Unary { op, expr } => ExprIr::Unary {
            op: match op {
                UnaryOpAst::Not => UnaryOpIr::Not,
                UnaryOpAst::Negate => UnaryOpIr::Negate,
                UnaryOpAst::Positive => UnaryOpIr::Positive,
                UnaryOpAst::Exists => UnaryOpIr::Exists,
                UnaryOpAst::NotExists => UnaryOpIr::NotExists,
            },
            expr: Box::new(lower_expr(expr, model)?),
        },
        ExprKindAst::Binary { op, left, right } => ExprIr::Binary {
            op: binary(*op),
            left: Box::new(lower_expr(left, model)?),
            right: Box::new(lower_expr(right, model)?),
        },
        ExprKindAst::Aggregate { function, argument } => ExprIr::Aggregate {
            function: match function {
                AggregateAst::Count => AggregateIr::Count,
                AggregateAst::Sum => AggregateIr::Sum,
                AggregateAst::Min => AggregateIr::Min,
                AggregateAst::Max => AggregateIr::Max,
            },
            argument: argument
                .as_ref()
                .map(|x| lower_expr(x, model).map(Box::new))
                .transpose()?,
        },
        ExprKindAst::CollectionQuantifier {
            quantifier,
            variable,
            collection,
            predicate,
        } => ExprIr::CollectionQuantifier {
            quantifier: match quantifier {
                CollectionQuantifierAst::All => CollectionQuantifierIr::All,
                CollectionQuantifierAst::Any => CollectionQuantifierIr::Any,
                CollectionQuantifierAst::None => CollectionQuantifierIr::None,
            },
            variable: variable.clone(),
            collection: Box::new(lower_expr(collection, model)?),
            predicate: Box::new(lower_expr(predicate, model)?),
        },
    })
}

pub(super) fn exact(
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
pub(super) fn duration_ns(text: &str, span: crate::span::SourceSpan) -> Result<String, LowerError> {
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
    let (whole, fraction) = text[..split].split_once('.').unwrap_or((&text[..split], ""));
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
pub(super) fn lower_fields(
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
                default: f
                    .default
                    .as_ref()
                    .map(|d| lower_expr(d, model).map(|e| constant(&e)))
                    .transpose()?,
            })
        })
        .collect()
}
/// An ENV default (a constant, checked by `semantic.rs`) as core IR.
fn constant(e: &ExprIr) -> crate::core_ir::ir::CoreExpr {
    use crate::core_ir::ir::{CoreExpr, PathRoot, RecordField};
    let boxed = |e: &ExprIr| Box::new(constant(e));
    match e {
        ExprIr::Literal { value } => CoreExpr::Literal { value: value.clone() },
        ExprIr::Array { items } => CoreExpr::Array { items: items.iter().map(constant).collect() },
        ExprIr::Record { fields } => CoreExpr::Record {
            fields: fields.iter().map(|f| RecordField { name: f.name.clone(), value: constant(&f.value) }).collect(),
        },
        ExprIr::Unary { op, expr } => CoreExpr::Unary { op: *op, expr: boxed(expr) },
        ExprIr::Binary { op, left, right } => CoreExpr::Binary { op: *op, left: boxed(left), right: boxed(right) },
        // Not constants: rejected by `semantic.rs` before lowering.
        ExprIr::Path { .. } | ExprIr::Aggregate { .. } | ExprIr::CollectionQuantifier { .. } => CoreExpr::Path {
            root: PathRoot::Environment,
            segments: Vec::new(),
        },
    }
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
pub(super) fn lower_semantic_type(t: &SemanticType) -> TypeIr {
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
pub(super) fn lower_runtime(r: &RuntimeDeclAst) -> Result<RuntimeDefaultsIr, LowerError> {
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
pub(super) fn default_runtime() -> RuntimeDefaultsIr {
    RuntimeDefaultsIr {
        unmatched_tool: DecisionIr::Block,
        malformed_event: DecisionIr::Block,
        missing_value: DecisionIr::Block,
        evaluation_error: DecisionIr::Block,
        max_lateness: None,
    }
}
pub(super) fn decision(e: EffectAst) -> DecisionIr {
    match e {
        EffectAst::Allow => DecisionIr::Allow,
        EffectAst::Warn => DecisionIr::Warn,
        EffectAst::RequireHumanApproval => DecisionIr::RequireHumanApproval,
        EffectAst::Block => DecisionIr::Block,
    }
}
fn select_mode(m: SelectModeAst) -> SelectModeIr {
    match m {
        SelectModeAst::Scalar => SelectModeIr::Scalar,
        SelectModeAst::Latest => SelectModeIr::Latest,
        SelectModeAst::First => SelectModeIr::First,
        SelectModeAst::All => SelectModeIr::All,
        SelectModeAst::Distinct => SelectModeIr::Distinct,
    }
}
pub(super) fn binary(o: BinaryOpAst) -> BinaryOpIr {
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
