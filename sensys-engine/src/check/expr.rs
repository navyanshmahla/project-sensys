//! `ExprIr` to symbolic values, following `Interpreter::expr` in
//! `optimizer/reference/ir.rs` case for case.
use super::symbols::{ArrKind, Encoder, Fault, Item, Node, SymArr};
use super::val::{SymBool, SymVal};
use crate::policy_ir::{BinaryOpIr, CollectionQuantifierIr, ExprIr, PathRootIr, UnaryOpIr};
use std::collections::BTreeMap;
use z3::ast::Bool;

/// The symbolic result of an expression.
#[derive(Clone, Debug)]
pub(crate) enum Sym {
    Val(SymVal),
    Arr(SymArr),
    /// A record value; only its presence and fault matter to scalar code.
    Rec { fault: Fault, present: Bool },
}

/// Supplies binding values for one policy.
pub(crate) trait Bindings {
    /// The binding's full value (`self.binding(name)`), as a tree.
    fn value(&self, ex: &Ex, name: &str) -> Node;
    /// `binding EXISTS` on a bare binding path (`binding_exists`).
    fn exists(&self, ex: &Ex, name: &str) -> SymBool;
}

/// Lexical scope: row aliases, quantifier variables and group substitutions.
#[derive(Clone, Default)]
pub(crate) struct Scope {
    pub aliases: BTreeMap<String, Node>,
    pub vars: BTreeMap<String, Node>,
    pub subst: Vec<(ExprIr, Sym)>,
}

/// Expression evaluator for one policy.
pub(crate) struct Ex<'e, 'p> {
    pub enc: &'e Encoder<'p>,
    pub event: &'e Node,
    pub env: &'e Node,
    pub bindings: &'e dyn Bindings,
}

impl Ex<'_, '_> {
    pub fn eval(&self, e: &ExprIr, scope: &Scope) -> Sym {
        if let Some((_, s)) = scope.subst.iter().find(|(k, _)| k == e) {
            return s.clone();
        }
        let vals = &self.enc.vals;
        match e {
            ExprIr::Literal { value } => Sym::Val(vals.literal(value)),
            ExprIr::Path { root, segments } => {
                let node = match root {
                    PathRootIr::Event => self.event.clone(),
                    PathRootIr::Environment => self.env.clone(),
                    PathRootIr::Alias(n) => match scope.aliases.get(n) {
                        Some(node) => node.clone(),
                        None => return Sym::Val(vals.fault_error()),
                    },
                    PathRootIr::Variable(n) => match scope.vars.get(n) {
                        Some(node) => node.clone(),
                        None => return Sym::Val(vals.fault_error()),
                    },
                    PathRootIr::Binding(n) => self.bindings.value(self, n),
                };
                self.path(&node, segments)
            }
            ExprIr::Array { items } => {
                let mut fault = Fault::none();
                let mut out = Vec::new();
                // Items are evaluated in order; the first fault wins.
                for item in items {
                    let v = self.scalar(&self.eval(item, scope));
                    fault = fault.then(&Fault::of(&v));
                    out.push(Item::fixed(v));
                }
                Sym::Arr(SymArr { fault, present: Bool::from_bool(true), kind: ArrKind::Items(out) })
            }
            ExprIr::Record { fields } => {
                let mut fault = Fault::none();
                for f in fields {
                    fault = fault.then(&self.fault_of(&self.eval(&f.value, scope)));
                }
                Sym::Rec { fault, present: Bool::from_bool(true) }
            }
            ExprIr::Unary { op: op @ (UnaryOpIr::Exists | UnaryOpIr::NotExists), expr }
                if matches!(expr.as_ref(), ExprIr::Path { root: PathRootIr::Binding(_), segments } if segments.is_empty()) =>
            {
                let ExprIr::Path { root: PathRootIr::Binding(name), .. } = expr.as_ref() else {
                    unreachable!()
                };
                let exists = self.bindings.exists(self, name);
                let b = if *op == UnaryOpIr::Exists { exists.b.clone() } else { exists.b.not() };
                Sym::Val(vals.from_bool(&SymBool { b, ..exists }))
            }
            ExprIr::Unary { op: op @ (UnaryOpIr::Exists | UnaryOpIr::NotExists), expr } => {
                let inner = self.eval(expr, scope);
                let (fault, present) = match &inner {
                    Sym::Val(v) => (Fault::of(v), vals.present(&v.v)),
                    Sym::Arr(a) => (a.fault.clone(), Bool::and(&[&a.present, &nonempty(a)])),
                    Sym::Rec { fault, present } => (fault.clone(), present.clone()),
                };
                let b = if *op == UnaryOpIr::Exists { present } else { present.not() };
                Sym::Val(with_fault(&fault, vals.ok(vals.bool_v(&b))))
            }
            ExprIr::Unary { op, expr } => {
                Sym::Val(vals.unary(*op, &self.scalar(&self.eval(expr, scope))))
            }
            ExprIr::Binary { op: op @ (BinaryOpIr::And | BinaryOpIr::Or), left, right } => {
                let l = self.scalar(&self.eval(left, scope));
                let lb = vals.boolean(&l);
                let short = if *op == BinaryOpIr::And { lb.b.not() } else { lb.b.clone() };
                let constant = vals.ok(vals.bool_v(&Bool::from_bool(*op == BinaryOpIr::Or)));
                let r = self.scalar(&self.eval(right, scope));
                let full = vals.binary(*op, &l, &r);
                Sym::Val(SymVal::ite(
                    &lb.fault(),
                    &vals.from_bool(&lb),
                    &SymVal::ite(&short, &constant, &full),
                ))
            }
            ExprIr::Binary { op: op @ (BinaryOpIr::In | BinaryOpIr::NotIn), left, right } => {
                let l = vals.required(&self.scalar(&self.eval(left, scope)));
                let r = self.eval(right, scope);
                let found = self.membership(&l, &r);
                let found = if *op == BinaryOpIr::In {
                    found
                } else {
                    SymVal { v: vals.bool_v(&vals.get_bool(&found.v).not()), ..found }
                };
                Sym::Val(l.then(&found))
            }
            ExprIr::Binary { op, left, right } => {
                let (l, r) = (self.eval(left, scope), self.eval(right, scope));
                if matches!(op, BinaryOpIr::Eq | BinaryOpIr::Neq) && compound(&l) && compound(&r) {
                    self.enc.approximate("equality between arrays or records");
                    let unknown = self.enc.fresh_bool("compound_eq");
                    let (l, r) = (self.scalar(&l), self.scalar(&r));
                    let fault = Fault::of(&vals.required(&l)).then(&Fault::of(&vals.required(&r)));
                    return Sym::Val(with_fault(&fault, vals.ok(vals.bool_v(&unknown))));
                }
                Sym::Val(vals.binary(*op, &self.scalar(&l), &self.scalar(&r)))
            }
            ExprIr::Aggregate { .. } => Sym::Val(vals.fault_error()),
            ExprIr::CollectionQuantifier { quantifier, variable, collection, predicate } => {
                let c = self.eval(collection, scope);
                Sym::Val(self.quantifier(*quantifier, variable, &c, predicate, scope))
            }
        }
    }

    /// Evaluates to a `SymBool` (`expr(..)?.boolean()?`).
    pub fn boolean(&self, e: &ExprIr, scope: &Scope) -> SymBool {
        self.enc.vals.boolean(&self.scalar(&self.eval(e, scope)))
    }

    /// `Value::path(segments)` over a tree.
    pub fn path(&self, node: &Node, segments: &[String]) -> Sym {
        let vals = &self.enc.vals;
        match node {
            Node::Leaf(v) => {
                if segments.is_empty() {
                    return Sym::Val(v.clone());
                }
                // Through a scalar: Missing stays Missing, anything else errors.
                let missing = vals.ok(vals.missing_v());
                Sym::Val(v.then(&SymVal::ite(&vals.is_missing(&v.v), &missing, &vals.fault_error())))
            }
            Node::Arr(a) => {
                if segments.is_empty() {
                    return Sym::Arr(a.clone());
                }
                let missing = vals.ok(vals.missing_v());
                Sym::Val(with_fault(&a.fault, SymVal::ite(&a.present, &vals.fault_error(), &missing)))
            }
            Node::Rec { fault, present, fields } => {
                let Some((head, rest)) = segments.split_first() else {
                    return Sym::Rec { fault: fault.clone(), present: present.clone() };
                };
                let inner = match fields.get(head) {
                    Some(child) => self.path(child, rest),
                    None => Sym::Val(vals.ok(vals.missing_v())),
                };
                let missing = Sym::Val(vals.ok(vals.missing_v()));
                with_fault_sym(fault, ite_sym(self, present, &inner, &missing))
            }
        }
    }

    /// Views any result as a scalar: arrays and records become `compound`.
    pub fn scalar(&self, s: &Sym) -> SymVal {
        let vals = &self.enc.vals;
        match s {
            Sym::Val(v) => v.clone(),
            Sym::Arr(a) => {
                let id = self.enc.fresh_int("array");
                let v = a.present.ite(&vals.compound_v(&id), &vals.missing_v());
                with_fault(&a.fault, vals.ok(v))
            }
            Sym::Rec { fault, present } => {
                let id = self.enc.fresh_int("record");
                let v = present.ite(&vals.compound_v(&id), &vals.missing_v());
                with_fault(fault, vals.ok(v))
            }
        }
    }

    fn fault_of(&self, s: &Sym) -> Fault {
        match s {
            Sym::Val(v) => Fault::of(v),
            Sym::Arr(a) => a.fault.clone(),
            Sym::Rec { fault, .. } => fault.clone(),
        }
    }

    /// `binary(In, left, right)` after `left` was required: right fault, right
    /// Missing, right not an array, then membership by structural equality.
    fn membership(&self, l: &SymVal, r: &Sym) -> SymVal {
        let vals = &self.enc.vals;
        match r {
            Sym::Val(v) => {
                let missing = vals.fault_missing();
                v.then(&SymVal::ite(&vals.is_missing(&v.v), &missing, &vals.fault_error()))
            }
            Sym::Rec { fault, present } => {
                with_fault(fault, SymVal::ite(present, &vals.fault_error(), &vals.fault_missing()))
            }
            Sym::Arr(a) => {
                let found = match &a.kind {
                    ArrKind::Items(items) => {
                        Bool::or(&items.iter().map(|i| Bool::and(&[&i.active, &i.v.v.eq(&l.v)])).collect::<Vec<_>>())
                    }
                    ArrKind::Opaque { member, nonempty } => {
                        let m = member.apply(&[&l.v]).as_bool().unwrap();
                        self.enc.fact(m.implies(nonempty));
                        m
                    }
                };
                let result = SymVal::ite(&a.present, &vals.ok(vals.bool_v(&found)), &vals.fault_missing());
                with_fault(&a.fault, result)
            }
        }
    }

    fn quantifier(
        &self,
        q: CollectionQuantifierIr,
        variable: &str,
        c: &Sym,
        predicate: &ExprIr,
        scope: &Scope,
    ) -> SymVal {
        let vals = &self.enc.vals;
        let a = match c {
            Sym::Arr(a) => a,
            Sym::Val(v) => {
                let missing = vals.fault_missing();
                return v.then(&SymVal::ite(&vals.is_missing(&v.v), &missing, &vals.fault_error()));
            }
            Sym::Rec { fault, present } => {
                return with_fault(fault, SymVal::ite(present, &vals.fault_error(), &vals.fault_missing()));
            }
        };
        let ArrKind::Items(items) = &a.kind else {
            self.enc.approximate("quantifier over an array of unknown contents");
            return with_fault(&a.fault, self.enc.unknown("quantifier"));
        };
        // Fold from the last element: each element either decides, faults, or
        // defers to the rest. Empty: ALL/NONE true, ANY false.
        let mut acc = vals.ok(vals.bool_v(&Bool::from_bool(q != CollectionQuantifierIr::Any)));
        for item in items.iter().rev() {
            let mut local = scope.clone();
            local.vars.insert(variable.to_string(), Node::Leaf(SymVal {
                missing: Bool::from_bool(false),
                error: Bool::from_bool(false),
                ..item.v.clone()
            }));
            let p = self.boolean(predicate, &local);
            let (decides, decision) = match q {
                CollectionQuantifierIr::All => (p.b.not(), false),
                CollectionQuantifierIr::None => (p.b.clone(), false),
                CollectionQuantifierIr::Any => (p.b.clone(), true),
            };
            let decided = vals.ok(vals.bool_v(&Bool::from_bool(decision)));
            let step = SymVal::ite(&p.fault(), &vals.from_bool(&p), &SymVal::ite(&decides, &decided, &acc));
            acc = SymVal::ite(&item.active, &step, &acc);
        }
        let result = SymVal::ite(&a.present, &acc, &vals.fault_missing());
        with_fault(&a.fault, result)
    }
}

fn compound(s: &Sym) -> bool {
    !matches!(s, Sym::Val(_))
}

fn nonempty(a: &SymArr) -> Bool {
    match &a.kind {
        ArrKind::Items(items) => Bool::or(&items.iter().map(|i| &i.active).collect::<Vec<_>>()),
        ArrKind::Opaque { nonempty, .. } => nonempty.clone(),
    }
}

/// `v`, unless `fault` holds first.
pub(crate) fn with_fault(fault: &Fault, v: SymVal) -> SymVal {
    let f = fault.any();
    SymVal {
        missing: f.ite(&fault.missing, &v.missing),
        error: f.ite(&fault.error, &v.error),
        v: v.v,
    }
}

fn with_fault_sym(fault: &Fault, s: Sym) -> Sym {
    match s {
        Sym::Val(v) => Sym::Val(with_fault(fault, v)),
        Sym::Arr(mut a) => {
            a.fault = fault.then(&a.fault);
            Sym::Arr(a)
        }
        Sym::Rec { fault: inner, present } => Sym::Rec { fault: fault.then(&inner), present },
    }
}

/// `if cond then a else b` over results of possibly different shapes.
fn ite_sym(ex: &Ex, cond: &Bool, a: &Sym, b: &Sym) -> Sym {
    match (a, b) {
        (Sym::Val(x), Sym::Val(y)) => Sym::Val(SymVal::ite(cond, x, y)),
        (Sym::Rec { fault: fa, present: pa }, Sym::Rec { fault: fb, present: pb }) => Sym::Rec {
            fault: Fault {
                missing: cond.ite(&fa.missing, &fb.missing),
                error: cond.ite(&fa.error, &fb.error),
            },
            present: cond.ite(pa, pb),
        },
        // `b` is the Missing value of an absent record field.
        (Sym::Arr(x), Sym::Val(_)) => {
            let mut x = x.clone();
            x.present = Bool::and(&[cond, &x.present]);
            Sym::Arr(x)
        }
        (Sym::Rec { fault, present }, Sym::Val(_)) => Sym::Rec {
            fault: Fault {
                missing: Bool::and(&[cond, &fault.missing]),
                error: Bool::and(&[cond, &fault.error]),
            },
            present: Bool::and(&[cond, present]),
        },
        _ => Sym::Val(SymVal::ite(cond, &ex.scalar(a), &ex.scalar(b))),
    }
}
