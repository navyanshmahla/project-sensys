//! The type of a let, computed from its query nodes, so that front ends
//! without a type checker (the Python SDK) get the same types as `.sensys`.
//!
//! Best effort: whatever cannot be known is `any`, which the schema check
//! does not look into. Object fields come out sorted by name; a field's type
//! is wrapped in `optional` when the field is optional. Reading through an
//! optional value gives an optional result. Aggregates and functions type
//! themselves (`AggregateFn::result_type`, `ScalarFn::result_type`).

use super::ext::Registry;
use super::ir::*;
use std::collections::BTreeMap;

/// What the types of a rule's queries depend on.
pub(crate) struct Context<'a> {
    pub event_kinds: &'a [EventKindDecl],
    pub environment: &'a [FieldSchemaIr],
    pub registry: &'a Registry,
}

/// The type of the value materialized at `root`. `lets` are the lets
/// declared before it, with their types.
pub(crate) fn let_type(
    ctx: &Context,
    trigger: &Trigger,
    lets: &[Let],
    nodes: &[Node],
    root: NodeId,
) -> TypeIr {
    let typer = Typer {
        ctx,
        event: event_row(ctx.event_kinds, &trigger.kind, &trigger.matching),
        lets,
        nodes: nodes.iter().map(|n| (n.id, &n.op)).collect(),
    };
    typer.node(root, 0).value.unwrap_or(TypeIr::Any)
}

/// An object type from named field types, in canonical form.
pub(crate) fn object(fields: impl IntoIterator<Item = (String, TypeIr)>) -> TypeIr {
    let sorted: BTreeMap<String, TypeIr> = fields.into_iter().collect();
    TypeIr::Object {
        fields: sorted
            .into_iter()
            .map(|(name, ty)| FieldSchemaIr {
                name,
                optional: matches!(ty, TypeIr::Optional { .. }),
                ty,
                default: None,
            })
            .collect(),
    }
}

/// A declared type in canonical form: sorted fields, optional fields
/// wrapped, no defaults.
fn canonical(ty: &TypeIr) -> TypeIr {
    match ty {
        TypeIr::Object { fields } => object(fields.iter().map(|f| (f.name.clone(), field_type(f)))),
        TypeIr::Array { items } => TypeIr::Array {
            items: Box::new(canonical(items)),
        },
        TypeIr::Optional { inner } => TypeIr::Optional {
            inner: Box::new(canonical(inner)),
        },
        other => other.clone(),
    }
}

fn field_type(f: &FieldSchemaIr) -> TypeIr {
    let ty = canonical(&f.ty);
    if f.optional && !matches!(ty, TypeIr::Optional { .. }) {
        optional(ty)
    } else {
        ty
    }
}

fn optional(ty: TypeIr) -> TypeIr {
    TypeIr::Optional {
        inner: Box::new(ty),
    }
}

fn base(ty: &TypeIr) -> &TypeIr {
    match ty {
        TypeIr::Optional { inner } => base(inner),
        other => other,
    }
}

/// Events of `kind`, narrowed to the variant `matching` fixes.
fn event_row(kinds: &[EventKindDecl], kind: &str, matching: &[FieldMatch]) -> TypeIr {
    let Some(decl) = kinds.iter().find(|k| k.name == kind) else {
        return TypeIr::Any;
    };
    let mut fields: Vec<&FieldSchemaIr> = decl.fields.iter().collect();
    let variant = decl.key.as_ref().and_then(|key| {
        matching.iter().find_map(|m| match &m.value {
            LiteralIr::String(s) if m.path.len() == 1 && &m.path[0] == key => {
                decl.variants.iter().find(|v| &v.key == s)
            }
            _ => None,
        })
    });
    if let Some(v) = variant {
        fields.extend(&v.fields);
    }
    object(fields.into_iter().map(|f| (f.name.clone(), field_type(f))))
}

#[derive(Default)]
struct Scope {
    aliases: BTreeMap<String, TypeIr>,
    groups: BTreeMap<u32, TypeIr>,
    aggregates: BTreeMap<u32, TypeIr>,
    value: Option<TypeIr>,
}

struct Typer<'a> {
    ctx: &'a Context<'a>,
    event: TypeIr,
    lets: &'a [Let],
    nodes: BTreeMap<NodeId, &'a Op>,
}

impl Typer<'_> {
    /// `depth` guards against cycles, which validation reports.
    fn node(&self, id: NodeId, depth: usize) -> Scope {
        let Some(op) = self.nodes.get(&id) else {
            return Scope::default();
        };
        if depth > self.nodes.len() {
            return Scope::default();
        }
        let input = |i: &NodeId| self.node(*i, depth + 1);
        let none = BTreeMap::new();
        match op {
            Op::Scan {
                kind,
                alias,
                matching,
                ..
            } => Scope {
                aliases: BTreeMap::from([(
                    alias.clone(),
                    event_row(self.ctx.event_kinds, kind, matching),
                )]),
                ..Scope::default()
            },
            Op::LetRef { name, alias } => {
                let row = match self
                    .lets
                    .iter()
                    .find(|l| &l.name == name)
                    .map(|l| base(&l.result_type))
                {
                    Some(TypeIr::Array { items }) => items.as_ref().clone(),
                    _ => TypeIr::Any,
                };
                Scope {
                    aliases: BTreeMap::from([(alias.clone(), row)]),
                    ..Scope::default()
                }
            }
            Op::Join { left, right, .. } => {
                let mut scope = input(left);
                scope.aliases.extend(input(right).aliases);
                scope
            }
            Op::Filter { input: i, .. }
            | Op::Sort { input: i, .. }
            | Op::Limit { input: i, .. }
            | Op::TopK { input: i, .. }
            | Op::Distinct { input: i } => input(i),
            Op::Aggregate {
                input: i,
                keys,
                aggregates,
            } => {
                let rows = input(i);
                Scope {
                    groups: keys
                        .iter()
                        .map(|k| (k.slot, self.expr(&rows, &none, &k.expr)))
                        .collect(),
                    aggregates: aggregates
                        .iter()
                        .map(|a| {
                            let argument = a.argument.as_ref().map(|e| self.expr(&rows, &none, e));
                            let ty = match self.ctx.registry.aggregate(&a.function) {
                                Some(f) => f.result_type(argument.as_ref()),
                                None => TypeIr::Any,
                            };
                            (a.slot, ty)
                        })
                        .collect(),
                    ..Scope::default()
                }
            }
            Op::Project { input: i, expr } => {
                let mut scope = input(i);
                scope.value = Some(self.expr(&scope, &none, expr));
                scope
            }
            Op::Materialize { input: i, mode } => {
                let mut scope = input(i);
                let value = scope.value.take().unwrap_or(TypeIr::Any);
                scope.value = Some(match mode {
                    Cardinality::Scalar => value,
                    Cardinality::OptionalSingle => optional(value),
                    Cardinality::Array => TypeIr::Array {
                        items: Box::new(value),
                    },
                });
                scope
            }
        }
    }

    fn expr(&self, scope: &Scope, vars: &BTreeMap<String, TypeIr>, e: &CoreExpr) -> TypeIr {
        let ty = |e: &CoreExpr| self.expr(scope, vars, e);
        match e {
            CoreExpr::Literal { value } => match value {
                LiteralIr::String(_) => TypeIr::String,
                LiteralIr::Number(_) => TypeIr::Number,
                LiteralIr::Duration { .. } => TypeIr::Duration,
                LiteralIr::Boolean(_) => TypeIr::Boolean,
                LiteralIr::Null => TypeIr::Null,
            },
            CoreExpr::Path { root, segments } => {
                let root = match root {
                    PathRoot::Event => self.event.clone(),
                    PathRoot::Environment => object(
                        self.ctx
                            .environment
                            .iter()
                            .map(|f| (f.name.clone(), field_type(f))),
                    ),
                    PathRoot::Alias(name) => {
                        scope.aliases.get(name).cloned().unwrap_or(TypeIr::Any)
                    }
                    PathRoot::Let(name) => self
                        .lets
                        .iter()
                        .find(|l| &l.name == name)
                        .map_or(TypeIr::Any, |l| l.result_type.clone()),
                    PathRoot::Variable(name) => vars.get(name).cloned().unwrap_or(TypeIr::Any),
                };
                path(root, segments)
            }
            CoreExpr::Array { items } => TypeIr::Array {
                items: Box::new(items.first().map_or(TypeIr::Any, ty)),
            },
            CoreExpr::Record { fields } => {
                object(fields.iter().map(|f| (f.name.clone(), ty(&f.value))))
            }
            CoreExpr::Unary { op, .. } => match op {
                UnaryOpIr::Not | UnaryOpIr::Exists | UnaryOpIr::NotExists => TypeIr::Boolean,
                UnaryOpIr::Negate | UnaryOpIr::Positive => TypeIr::Number,
            },
            CoreExpr::Binary { op, left, right } => {
                use BinaryOpIr::*;
                use TypeIr::{Duration, Number, Timestamp};
                match op {
                    And | Or | Eq | Neq | Gt | Gte | Lt | Lte | In | NotIn => TypeIr::Boolean,
                    Multiply | Divide => Number,
                    Add | Subtract => match (base(&ty(left)), base(&ty(right)), op) {
                        (Number, Number, _) => Number,
                        (Timestamp, Duration, _) | (Duration, Timestamp, Add) => Timestamp,
                        (Timestamp, Timestamp, Subtract) => Duration,
                        (Duration, Duration, _) => Duration,
                        _ => TypeIr::Any,
                    },
                }
            }
            CoreExpr::Quantifier { .. } => TypeIr::Boolean,
            CoreExpr::Call { function, args } => match self.ctx.registry.function(function) {
                Some(f) => f.result_type(&args.iter().map(ty).collect::<Vec<_>>()),
                None => TypeIr::Any,
            },
            CoreExpr::GroupKey { slot } => scope.groups.get(slot).cloned().unwrap_or(TypeIr::Any),
            CoreExpr::AggregateValue { slot } => {
                scope.aggregates.get(slot).cloned().unwrap_or(TypeIr::Any)
            }
        }
    }
}

/// Reads `segments` from a value of type `ty`.
fn path(mut ty: TypeIr, segments: &[String]) -> TypeIr {
    for segment in segments {
        let was_optional = matches!(ty, TypeIr::Optional { .. });
        ty = match base(&ty) {
            TypeIr::Object { fields } => fields
                .iter()
                .find(|f| &f.name == segment)
                .map_or(TypeIr::Any, field_type),
            _ => TypeIr::Any,
        };
        if was_optional {
            ty = optional(ty);
        }
    }
    ty
}
