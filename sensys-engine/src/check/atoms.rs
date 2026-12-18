//! `ExprIr` in a boolean context, as four formulas: when it is TRUE, FALSE,
//! a MISSING fault or an ERROR fault. Follows `Interpreter::expr` in
//! `optimizer/reference/ir.rs` for the cases it understands; everything else
//! is opaque (any of the four), which can only hide warnings, never add them.
use super::domain::{CmpOp, VarType};
use super::formula::{Dnf, Lit, Res, Var, VarInfo, VarKey, Vars};
use crate::optimizer::reference::value::{binary, literal, unary};
use crate::optimizer::reference::Value;
use crate::policy_ir::{
    BinaryOpIr, EnvironmentSchemaIr, ExprIr, FieldSchemaIr, PathRootIr, ToolSchemaIr, TypeIr,
    UnaryOpIr,
};

#[derive(Debug, Clone)]
pub(crate) struct Cases {
    pub t: Dnf,
    pub f: Dnf,
    pub m: Dnf,
    pub e: Dnf,
}

impl Cases {
    fn constant(r: Res) -> Self {
        let pick = |x: Res| if x == r { Dnf::verum() } else { Dnf::falsum() };
        Self { t: pick(Res::T), f: pick(Res::F), m: pick(Res::M), e: pick(Res::E) }
    }
}

/// Builds formulas for the policies of one tool. Variables are shared by all
/// of them; each opaque expression gets its own id.
pub(crate) struct Builder<'a> {
    pub vars: Vars,
    tool: &'a ToolSchemaIr,
    env: Option<&'a EnvironmentSchemaIr>,
    next_opaque: usize,
}

impl<'a> Builder<'a> {
    pub fn new(tool: &'a ToolSchemaIr, env: Option<&'a EnvironmentSchemaIr>) -> Self {
        Self { vars: Vars::default(), tool, env, next_opaque: 0 }
    }

    pub fn cases(&mut self, e: &ExprIr) -> Cases {
        if let Some(value) = fold(e) {
            return Cases::constant(boolean(value));
        }
        let built = match e {
            ExprIr::Path { root, segments } => self.var(root, segments).map(|v| self.boolean_var(v)),
            ExprIr::Unary { op: UnaryOpIr::Not, expr } => {
                let c = self.cases(expr);
                Some(Cases { t: c.f, f: c.t, m: c.m, e: c.e })
            }
            ExprIr::Unary { op: op @ (UnaryOpIr::Exists | UnaryOpIr::NotExists), expr } => {
                self.exists(*op == UnaryOpIr::Exists, expr)
            }
            ExprIr::Binary { op: BinaryOpIr::And, left, right } => {
                let (l, r) = (self.cases(left), self.cases(right));
                self.and(&l, &r)
            }
            ExprIr::Binary { op: BinaryOpIr::Or, left, right } => {
                let (l, r) = (self.cases(left), self.cases(right));
                self.or(&l, &r)
            }
            ExprIr::Binary { op, left, right } => self.compare(*op, left, right),
            _ => None,
        };
        built.unwrap_or_else(|| self.opaque())
    }

    fn opaque(&mut self) -> Cases {
        let id = self.next_opaque;
        self.next_opaque += 1;
        let lit = |r| Dnf(vec![vec![Lit::Opaque(id, r)]]);
        Cases { t: lit(Res::T), f: lit(Res::F), m: lit(Res::M), e: lit(Res::E) }
    }

    fn lit(&self, lit: Lit) -> Dnf {
        Dnf::lit(&self.vars, lit)
    }

    /// MISSING when an optional variable is absent; FALSE otherwise.
    fn when_missing(&self, v: Var) -> Dnf {
        if self.vars.list[v].optional {
            self.lit(Lit::Missing(v))
        } else {
            Dnf::falsum()
        }
    }

    /// The value of a path used directly as a condition (`value.boolean()`).
    fn boolean_var(&self, v: Var) -> Cases {
        let m = self.when_missing(v);
        if self.vars.list[v].ty == VarType::Boolean {
            Cases {
                t: self.lit(Lit::Cmp(v, CmpOp::Eq, Value::Boolean(true))),
                f: self.lit(Lit::Cmp(v, CmpOp::Eq, Value::Boolean(false))),
                m,
                e: Dnf::falsum(),
            }
        } else {
            Cases { t: Dnf::falsum(), f: Dnf::falsum(), m, e: self.lit(Lit::Present(v)) }
        }
    }

    /// `path EXISTS`: absent values are FALSE, never a fault.
    fn exists(&mut self, positive: bool, expr: &ExprIr) -> Option<Cases> {
        let ExprIr::Path { root, segments } = expr else { return None };
        let v = self.var(root, segments)?;
        let present = self.lit(Lit::Present(v));
        let absent = self.when_missing(v);
        let (t, f) = if positive { (present, absent) } else { (absent, present) };
        Some(Cases { t, f, m: Dnf::falsum(), e: Dnf::falsum() })
    }

    /// `l AND r`: `l` decides unless it is TRUE.
    fn and(&self, l: &Cases, r: &Cases) -> Option<Cases> {
        let vars = &self.vars;
        Some(Cases {
            t: l.t.and(vars, &r.t)?,
            f: l.f.or(&l.t.and(vars, &r.f)?)?,
            m: l.m.or(&l.t.and(vars, &r.m)?)?,
            e: l.e.or(&l.t.and(vars, &r.e)?)?,
        })
    }

    /// `l OR r`: `l` decides unless it is FALSE.
    fn or(&self, l: &Cases, r: &Cases) -> Option<Cases> {
        let vars = &self.vars;
        Some(Cases {
            t: l.t.or(&l.f.and(vars, &r.t)?)?,
            f: l.f.and(vars, &r.f)?,
            m: l.m.or(&l.f.and(vars, &r.m)?)?,
            e: l.e.or(&l.f.and(vars, &r.e)?)?,
        })
    }

    /// `path op constant` or `constant op path`, and `path IN constant`.
    /// The path is required first, so an absent value is MISSING either way.
    fn compare(&mut self, op: BinaryOpIr, left: &ExprIr, right: &ExprIr) -> Option<Cases> {
        let (v, constant, swapped) = match (left, right) {
            (ExprIr::Path { root, segments }, other) => (self.var(root, segments)?, other, false),
            (other, ExprIr::Path { root, segments }) if !matches!(op, BinaryOpIr::In | BinaryOpIr::NotIn) => {
                (self.var(root, segments)?, other, true)
            }
            _ => return None,
        };
        let value = fold(constant)?.ok()?;
        if value == Value::Missing {
            return None;
        }
        let ty = self.vars.list[v].ty;
        let m = self.when_missing(v);
        let present = self.lit(Lit::Present(v));
        let none = Dnf::falsum;
        let (t, f, e) = match op {
            BinaryOpIr::In | BinaryOpIr::NotIn => {
                let Value::Array(items) = value else {
                    return Some(Cases { t: none(), f: none(), m, e: present });
                };
                let set: Vec<Value> = items.into_iter().filter(|x| ty.admits(x)).collect();
                let inside = self.lit(Lit::In(v, true, set.clone()));
                let outside = self.lit(Lit::In(v, false, set));
                if op == BinaryOpIr::In { (inside, outside, none()) } else { (outside, inside, none()) }
            }
            _ => {
                let cmp = CmpOp::from_ir(op)?;
                let cmp = if swapped { cmp.swap() } else { cmp };
                if !ty.admits(&value) {
                    // Values of different types are never equal and never ordered.
                    match cmp {
                        CmpOp::Eq => (none(), present, none()),
                        CmpOp::Neq => (present, none(), none()),
                        _ => (none(), none(), present),
                    }
                } else if cmp.ordering() && !ty.ordered() {
                    if ty == VarType::Boolean {
                        (none(), none(), present)
                    } else {
                        return None;
                    }
                } else {
                    let t = self.lit(Lit::Cmp(v, cmp, value.clone()));
                    let f = self.lit(Lit::Cmp(v, cmp.negate(), value));
                    (t, f, none())
                }
            }
        };
        Some(Cases { t, f, m, e })
    }

    /// A variable for `event.args...`, `event.tool_call_id`,
    /// `event.metadata.agent_id|run_id` or `env...` when it reaches a scalar
    /// the checker understands through required records only.
    fn var(&mut self, root: &PathRootIr, segments: &[String]) -> Option<Var> {
        let (ty, optional) = match root {
            PathRootIr::Event => match segments {
                [args, rest @ ..] if args == "args" => resolve(&self.tool.args, rest)?,
                [id] if id == "tool_call_id" => (VarType::String, false),
                // Metadata comes from the payload; treat it as possibly absent.
                [meta, id] if meta == "metadata" && (id == "agent_id" || id == "run_id") => {
                    (VarType::String, true)
                }
                _ => return None,
            },
            PathRootIr::Environment => resolve(&self.env?.fields, segments)?,
            _ => return None,
        };
        let key = VarKey { env: *root == PathRootIr::Environment, segments: segments.to_vec() };
        Some(self.vars.intern(VarInfo { key, ty, optional }))
    }
}

/// Walks record fields; only the last field may be optional.
fn resolve(fields: &[FieldSchemaIr], segments: &[String]) -> Option<(VarType, bool)> {
    let (head, rest) = segments.split_first()?;
    let field = fields.iter().find(|f| &f.name == head)?;
    let (ty, optional) = match &field.ty {
        TypeIr::Optional { inner } => (inner.as_ref(), true),
        ty => (ty, field.optional),
    };
    if rest.is_empty() {
        let ty = match ty {
            TypeIr::Number => VarType::Number,
            TypeIr::String => VarType::String,
            TypeIr::Boolean => VarType::Boolean,
            TypeIr::Duration => VarType::Duration,
            _ => return None,
        };
        return Some((ty, optional));
    }
    match ty {
        TypeIr::Object { fields } if !optional => resolve(fields, rest),
        _ => None,
    }
}

/// A constant expression's value, evaluated exactly as the reference does;
/// `None` when the expression reads anything.
pub(crate) fn fold(e: &ExprIr) -> Option<Result<Value, Res>> {
    let fault = |f: crate::optimizer::reference::Fault| match f {
        crate::optimizer::reference::Fault::Missing => Res::M,
        crate::optimizer::reference::Fault::Error(_) => Res::E,
    };
    Some(match e {
        ExprIr::Literal { value } => literal(value).map_err(fault),
        ExprIr::Array { items } => {
            let mut out = Vec::new();
            for item in items {
                match fold(item)? {
                    Ok(v) => out.push(v),
                    Err(r) => return Some(Err(r)),
                }
            }
            Ok(Value::Array(out))
        }
        ExprIr::Record { fields } => {
            let mut out = std::collections::BTreeMap::new();
            for f in fields {
                match fold(&f.value)? {
                    Ok(v) => {
                        out.insert(f.name.clone(), v);
                    }
                    Err(r) => return Some(Err(r)),
                }
            }
            Ok(Value::Record(out))
        }
        ExprIr::Unary { op, expr } => match fold(expr)? {
            Ok(v) => unary(*op, v).map_err(fault),
            Err(r) => Err(r),
        },
        ExprIr::Binary { op, left, right } => {
            let l = match fold(left)? {
                Ok(l) => l,
                Err(r) => return Some(Err(r)),
            };
            let r = fold(right)?;
            if let Err(f) = l.required() {
                return Some(Err(fault(f)));
            }
            if matches!(op, BinaryOpIr::And | BinaryOpIr::Or) {
                match l.boolean() {
                    Err(f) => return Some(Err(fault(f))),
                    Ok(b) if b == (*op == BinaryOpIr::Or) => return Some(Ok(Value::Boolean(b))),
                    Ok(_) => {}
                }
            }
            match r {
                Ok(r) => binary(*op, l, r).map_err(fault),
                Err(r) => Err(r),
            }
        }
        ExprIr::Path { .. } | ExprIr::Aggregate { .. } | ExprIr::CollectionQuantifier { .. } => {
            return None
        }
    })
}

/// A constant used as a condition (`value.boolean()`).
fn boolean(value: Result<Value, Res>) -> Res {
    match value {
        Ok(Value::Boolean(true)) => Res::T,
        Ok(Value::Boolean(false)) => Res::F,
        Ok(Value::Missing) => Res::M,
        Ok(_) => Res::E,
        Err(r) => r,
    }
}
