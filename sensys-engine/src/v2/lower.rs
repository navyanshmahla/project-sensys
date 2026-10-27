use super::ast::*;
use super::semantic::{SemanticModelV2, SemanticType, ValidatedProgramV2};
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
pub struct LowerErrorV2 {
    pub message: String,
    pub span: crate::span::SourceSpan,
}
impl fmt::Display for LowerErrorV2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at {:?}", self.message, self.span)
    }
}
impl std::error::Error for LowerErrorV2 {}

pub fn lower_sensys_v2(
    validated: ValidatedProgramV2,
    ctx: LoweringContext,
) -> Result<CompiledPolicyProgramIr, LowerErrorV2> {
    let ValidatedProgramV2 { ast, model } = validated;
    let runtime = ast
        .runtime
        .as_ref()
        .map(lower_runtime)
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
        .collect::<Result<Vec<_>, LowerErrorV2>>()?;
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
        ir_version: 2,
        tool_registry: tools,
        environment,
        agents,
        runtime,
        bundle: PolicyBundleV2Ir {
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
    model: &SemanticModelV2,
) -> Result<PolicyRuleV2Ir, LowerErrorV2> {
    let trigger = TriggerV2Ir {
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
            .ok_or_else(|| LowerErrorV2 {
                message: format!("missing validated type for binding `{}`", binding.name),
                span: binding.span,
            })?;
        bindings.push(BindingIr {
            name: binding.name.clone(),
            query: lower_query(&binding.query, model)?,
            result_type: lower_semantic_type(ty),
        });
    }
    Ok(PolicyRuleV2Ir {
        policy_id: policy.id.clone(),
        description: policy.description.clone().unwrap_or_default(),
        trigger,
        bindings,
        requirements: policy
            .requirements
            .iter()
            .map(|e| lower_expr(e, model))
            .collect::<Result<_, _>>()?,
        effects: EffectsV2Ir {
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

fn lower_query(query: &QueryAst, model: &SemanticModelV2) -> Result<QueryIr, LowerErrorV2> {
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
            .collect::<Result<_, LowerErrorV2>>()?,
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
            .collect::<Result<_, LowerErrorV2>>()?,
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
fn lower_relation(r: &RelationAst, model: &SemanticModelV2) -> Result<RelationIr, LowerErrorV2> {
    let source = match &r.source {
        RelationSourceAst::Binding { name } => RelationSourceIr::Binding { name: name.clone() },
        RelationSourceAst::ToolStream { tool, status } => RelationSourceIr::ToolStream {
            tool: tool.clone(),
            status: match status {
                HistoricalStatusAst::Completed => HistoricalStatusIr::Completed,
                HistoricalStatusAst::Failed => HistoricalStatusIr::Failed,
                HistoricalStatusAst::Proposed => {
                    return Err(LowerErrorV2 {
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
    model: &SemanticModelV2,
) -> Result<TemporalScopeIr, LowerErrorV2> {
    match t {
        TemporalScopeAst::Before { anchor, .. } => Ok(TemporalScopeIr::Before {
            anchor: lower_expr(anchor, model)?,
        }),
        TemporalScopeAst::WithinSteps { steps, .. } => {
            Ok(TemporalScopeIr::WithinSteps { steps: *steps })
        }
        TemporalScopeAst::WithinDuration { literal, span } => Ok(TemporalScopeIr::WithinDuration {
            nanoseconds: duration_ns(literal).ok_or_else(|| LowerErrorV2 {
                message: format!("invalid duration `{literal}`"),
                span: *span,
            })?,
        }),
    }
}

fn lower_expr(e: &ExprAst, model: &SemanticModelV2) -> Result<ExprIr, LowerErrorV2> {
    Ok(match &e.kind {
        ExprKindAst::Literal(v) => ExprIr::Literal {
            value: match v {
                LiteralAst::String(s) => LiteralIr::String(s.clone()),
                LiteralAst::Boolean(b) => LiteralIr::Boolean(*b),
                LiteralAst::Null => LiteralIr::Null,
                LiteralAst::Number(n) => LiteralIr::Number(exact(n, false, e.span)?),
                LiteralAst::Percentage(n) => LiteralIr::Number(exact(n, true, e.span)?),
                LiteralAst::Duration(d) => LiteralIr::Duration {
                    nanoseconds: duration_ns(d).ok_or_else(|| LowerErrorV2 {
                        message: format!("invalid duration `{d}`"),
                        span: e.span,
                    })?,
                },
            },
        },
        ExprKindAst::Path(parts) => ExprIr::Path {
            root: model
                .path_roots
                .get(&e.id)
                .cloned()
                .ok_or_else(|| LowerErrorV2 {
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
                .collect::<Result<_, LowerErrorV2>>()?,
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

fn exact(
    text: &str,
    percent: bool,
    span: crate::span::SourceSpan,
) -> Result<ExactNumberIr, LowerErrorV2> {
    let mut pieces = text.split('.');
    let whole = pieces.next().unwrap_or("0");
    let fraction = pieces.next();
    if pieces.next().is_some() {
        return Err(LowerErrorV2 {
            message: "malformed exact number".into(),
            span,
        });
    }
    let (mut numerator, mut denominator) = if let Some(frac) = fraction {
        let digits = format!("{whole}{frac}");
        (
            digits.parse::<BigInt>().map_err(|_| LowerErrorV2 {
                message: "malformed exact number".into(),
                span,
            })?,
            BigInt::from(10u8).pow(frac.len() as u32),
        )
    } else {
        (
            whole.parse::<BigInt>().map_err(|_| LowerErrorV2 {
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
fn duration_ns(text: &str) -> Option<String> {
    let split = text.find(|c: char| !c.is_ascii_digit())?;
    let value = text[..split].parse::<BigInt>().ok()?;
    let factor = match &text[split..].to_ascii_lowercase()[..] {
        "ns" => BigInt::from(1u8),
        "us" => BigInt::from(1_000u64),
        "ms" => BigInt::from(1_000_000u64),
        "s" => BigInt::from(1_000_000_000u64),
        "m" => BigInt::from(60_000_000_000u64),
        "h" => BigInt::from(3_600_000_000_000u64),
        "d" => BigInt::from(86_400_000_000_000u64),
        _ => return None,
    };
    Some((value * factor).to_string())
}
fn lower_fields(
    fields: &[FieldDeclAst],
    model: &SemanticModelV2,
) -> Result<Vec<FieldSchemaIr>, LowerErrorV2> {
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
                    .map(|d| lower_expr(d, model))
                    .transpose()?,
            })
        })
        .collect()
}
fn lower_type(t: &TypeAst, model: &SemanticModelV2) -> Result<TypeIr, LowerErrorV2> {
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
fn lower_semantic_type(t: &SemanticType) -> TypeIr {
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
fn lower_runtime(r: &RuntimeDeclAst) -> RuntimeDefaultsIr {
    RuntimeDefaultsIr {
        unmatched_tool: decision(r.unmatched_tool),
        malformed_event: decision(r.malformed_event),
        missing_value: decision(r.missing_value),
        evaluation_error: decision(r.evaluation_error),
        max_lateness: r.max_lateness.as_deref().and_then(duration_ns),
    }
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
fn select_mode(m: SelectModeAst) -> SelectModeIr {
    match m {
        SelectModeAst::Scalar => SelectModeIr::Scalar,
        SelectModeAst::Latest => SelectModeIr::Latest,
        SelectModeAst::First => SelectModeIr::First,
        SelectModeAst::All => SelectModeIr::All,
        SelectModeAst::Distinct => SelectModeIr::Distinct,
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
