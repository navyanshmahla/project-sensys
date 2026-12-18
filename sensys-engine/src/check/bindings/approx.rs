//! Every binding is an unknown value of its declared result type that may
//! also be Missing or Error. Sound for proofs: any real binding value is one
//! of these.
use crate::check::expr::{with_fault, Bindings, Ex};
use crate::check::symbols::{Fault, Node};
use crate::check::val::SymBool;
use crate::policy_ir::BindingIr;
use std::cell::RefCell;
use std::collections::BTreeMap;
use z3::ast::Bool;

pub(crate) struct Approx<'b> {
    bindings: &'b [BindingIr],
    values: RefCell<BTreeMap<String, Node>>,
    exists: RefCell<BTreeMap<String, SymBool>>,
}

impl<'b> Approx<'b> {
    pub fn new(bindings: &'b [BindingIr]) -> Self {
        Self { bindings, values: RefCell::default(), exists: RefCell::default() }
    }
}

pub(crate) fn faulted(fault: &Fault, node: Node) -> Node {
    match node {
        Node::Leaf(v) => Node::Leaf(with_fault(fault, v)),
        Node::Arr(mut a) => {
            a.fault = fault.then(&a.fault);
            Node::Arr(a)
        }
        Node::Rec { fault: inner, present, fields } => {
            Node::Rec { fault: fault.then(&inner), present, fields }
        }
    }
}

impl Bindings for Approx<'_> {
    fn value(&self, ex: &Ex, name: &str) -> Node {
        if let Some(n) = self.values.borrow().get(name) {
            return n.clone();
        }
        let enc = ex.enc;
        enc.approximate(format!("binding `{name}` treated as an unknown value"));
        let ty = self.bindings.iter().find(|b| b.name == name).map(|b| b.result_type.clone());
        let hint = format!("binding.{name}");
        let node = match ty {
            Some(ty) => {
                let (m, e) = (enc.fresh_bool(&format!("{hint}.m")), enc.fresh_bool(&format!("{hint}.e")));
                enc.fact(Bool::and(&[&m, &e]).not());
                faulted(&Fault { missing: m, error: e }, enc.typed(&hint, &ty))
            }
            None => Node::Leaf(enc.vals.fault_error()),
        };
        self.values.borrow_mut().insert(name.to_string(), node.clone());
        node
    }

    fn exists(&self, ex: &Ex, name: &str) -> SymBool {
        if let Some(b) = self.exists.borrow().get(name) {
            return b.clone();
        }
        let enc = ex.enc;
        enc.approximate(format!("binding `{name}` treated as an unknown value"));
        let hint = format!("binding.{name}.exists");
        let (m, e) = (enc.fresh_bool(&format!("{hint}.m")), enc.fresh_bool(&format!("{hint}.e")));
        enc.fact(Bool::and(&[&m, &e]).not());
        let b = SymBool { b: enc.fresh_bool(&hint), missing: m, error: e };
        self.exists.borrow_mut().insert(name.to_string(), b.clone());
        b
    }
}
