//! Bounded exact encoding: each history stream (tool, status) has a fixed
//! number of symbolic rows. The active rows form a prefix with strictly
//! increasing steps, all before the proposed event; steps are distinct across
//! streams; timestamps are free. Bindings are computed exactly over those
//! rows, following `Interpreter::query_rows` and `query_finish` in
//! `optimizer/reference/ir.rs`. A model is a concrete history, so this
//! encoding gives examples, never proofs.
use super::approx::{faulted, Approx};
use crate::check::expr::{with_fault, Bindings, Ex, Scope, Sym};
use crate::check::symbols::{history_row, ArrKind, Encoder, Fault, Item, Node, RowSyms, SymArr};
use crate::check::val::{SymBool, SymVal};
use crate::policy_ir::{
    AggregateIr, BinaryOpIr, BindingIr, ExprIr, HistoricalStatusIr, OrderDirectionIr, PathRootIr,
    QueryIr, RelationSourceIr, SelectModeIr, StableKeyIr, TemporalScopeIr,
};
use num_bigint::BigInt;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use z3::ast::{Bool, Int, Real};

/// One symbolic history row; `active` says whether it exists.
pub(crate) struct Slot {
    pub active: Bool,
    pub row: RowSyms,
}

/// The symbolic history shared by every policy of one proposed event.
pub(crate) struct History {
    event_step: Int,
    event_time: Int,
    slots: usize,
    streams: RefCell<BTreeMap<(String, bool), Rc<Vec<Slot>>>>,
}

fn completed(status: HistoricalStatusIr) -> bool {
    status == HistoricalStatusIr::Completed
}

impl History {
    pub fn new(event_step: Int, event_time: Int, slots: usize) -> Self {
        Self { event_step, event_time, slots, streams: RefCell::default() }
    }

    /// The rows of `tool` with `status`, created on first use.
    pub fn stream(&self, enc: &Encoder, tool: &str, status: HistoricalStatusIr) -> Rc<Vec<Slot>> {
        let key = (tool.to_string(), completed(status));
        if let Some(s) = self.streams.borrow().get(&key) {
            return s.clone();
        }
        let mut slots: Vec<Slot> = Vec::new();
        if let Some(schema) = enc.program.tool_registry.iter().find(|t| t.name == tool) {
            let label = if completed(status) { "completed" } else { "failed" };
            for i in 0..self.slots {
                let row = history_row(enc, &format!("history.{tool}.{label}[{i}]"), schema, status);
                let active = enc.fresh_bool(&format!("history.{tool}.{label}[{i}].active"));
                enc.fact(active.implies(row.step.lt(&self.event_step)));
                if let Some(prev) = slots.last() {
                    enc.fact(active.implies(Bool::and(&[&prev.active, &prev.row.step.lt(&row.step)])));
                }
                for other in self.streams.borrow().values().flat_map(|s| s.iter()) {
                    let both = Bool::and(&[&active, &other.active]);
                    enc.fact(both.implies(row.step.eq(&other.row.step).not()));
                }
                slots.push(Slot { active, row });
            }
        }
        let slots = Rc::new(slots);
        self.streams.borrow_mut().insert(key, slots.clone());
        slots
    }

    /// Every stream that some binding read: (tool, status, rows).
    pub fn streams(&self) -> Vec<(String, HistoricalStatusIr, Rc<Vec<Slot>>)> {
        self.streams
            .borrow()
            .iter()
            .map(|((tool, done), s)| {
                let status = if *done { HistoricalStatusIr::Completed } else { HistoricalStatusIr::Failed };
                (tool.clone(), status, s.clone())
            })
            .collect()
    }
}

/// A candidate result row: whether it survives, and what it binds.
struct Cand {
    kept: Bool,
    scope: Scope,
}

/// Output of the row-determining stages.
struct Rows {
    fault: Fault,
    cands: Vec<Cand>,
    grouped: bool,
}

/// Exact binding values over the bounded history, for one policy.
pub(crate) struct Bounded<'b> {
    history: &'b History,
    bindings: &'b [BindingIr],
    fallback: Approx<'b>,
    values: RefCell<BTreeMap<String, Node>>,
    exists: RefCell<BTreeMap<String, SymBool>>,
    active: RefCell<BTreeSet<String>>,
}

impl<'b> Bounded<'b> {
    pub fn new(history: &'b History, bindings: &'b [BindingIr]) -> Self {
        Self {
            history,
            bindings,
            fallback: Approx::new(bindings),
            values: RefCell::default(),
            exists: RefCell::default(),
            active: RefCell::default(),
        }
    }

    fn query_rows(&self, ex: &Ex, q: &QueryIr) -> Option<Rows> {
        let enc = ex.enc;
        let vals = &enc.vals;
        if !q.joins.is_empty() {
            enc.approximate("bindings with joins");
            return None;
        }
        if !q.group_by.is_empty() {
            enc.approximate("bindings with GROUP BY");
            return None;
        }
        if !q.order_by.is_empty() {
            enc.approximate("bindings with ORDER BY");
            return None;
        }
        let RelationSourceIr::ToolStream { tool, status } = &q.from.source else {
            enc.approximate("bindings over another binding");
            return None;
        };
        let slots = self.history.stream(enc, tool, *status);
        let (ev_step, ev_time) = (&self.history.event_step, &self.history.event_time);

        let mut fault = Fault::none();
        let mut cands = Vec::new();
        // Scope, per row in history order (`relation`).
        let anchor = match q.from.temporal.as_ref().or(q.temporal.as_ref()) {
            Some(TemporalScopeIr::Before { anchor }) => {
                Some(ex.scalar(&ex.eval(anchor, &Scope::default())))
            }
            _ => None,
        };
        for slot in slots.iter() {
            let (step, time) = (&slot.row.step, &slot.row.time);
            let (in_scope, f) = match q.from.temporal.as_ref().or(q.temporal.as_ref()) {
                None => (Bool::from_bool(true), Fault::none()),
                Some(TemporalScopeIr::Before { .. }) => {
                    let anchor = anchor.as_ref().expect("anchor");
                    let row_step = vals.ok(vals.num_v(&step.to_real()));
                    let b = vals.boolean(&vals.binary(BinaryOpIr::Lt, &row_step, anchor));
                    (b.b.clone(), Fault { missing: b.missing, error: b.error })
                }
                Some(TemporalScopeIr::WithinSteps { steps }) => {
                    let k = Int::from_u64(*steps);
                    (Bool::and(&[&step.lt(ev_step), &(ev_step - step).le(&k)]), Fault::none())
                }
                Some(TemporalScopeIr::WithinDuration { nanoseconds }) => {
                    match nanoseconds.parse::<BigInt>() {
                        Ok(w) if w >= BigInt::from(0) => {
                            let w = crate::check::val::int_lit(&w);
                            let lo = ev_time - &w;
                            (Bool::and(&[&step.lt(ev_step), &time.le(ev_time), &time.ge(&lo)]), Fault::none())
                        }
                        _ => (Bool::from_bool(false), error_fault()),
                    }
                }
            };
            fault = fault.then(&gate(&slot.active, &f));
            let mut scope = Scope::default();
            scope.aliases.insert(q.from.alias.clone(), slot.row.node.clone());
            cands.push(Cand { kept: Bool::and(&[&slot.active, &in_scope]), scope });
        }

        // WHERE, filter-major: each filter runs over the rows kept so far.
        for filter in &q.filters {
            for c in cands.iter_mut() {
                let b = ex.boolean(filter, &c.scope);
                fault = fault.then(&gate(&c.kept, &Fault { missing: b.missing.clone(), error: b.error.clone() }));
                c.kept = Bool::and(&[&c.kept, &b.b]);
            }
        }

        // Grouping without keys: one group holding every kept row.
        let mut aggregates = Vec::new();
        collect_aggregates(&q.select.value, &mut aggregates);
        if let Some(h) = &q.having {
            collect_aggregates(h, &mut aggregates);
        }
        let grouped = !aggregates.is_empty();
        if grouped {
            let mut scope = Scope::default();
            for a in &aggregates {
                let ExprIr::Aggregate { function, argument } = a else { continue };
                let (v, f) = aggregate(ex, *function, argument.as_deref(), &cands);
                fault = fault.then(&f);
                scope.subst.push((a.clone(), Sym::Val(v)));
            }
            cands = vec![Cand { kept: Bool::from_bool(true), scope }];
        }

        if let Some(h) = &q.having {
            for c in cands.iter_mut() {
                let b = ex.boolean(h, &c.scope);
                fault = fault.then(&gate(&c.kept, &Fault { missing: b.missing.clone(), error: b.error.clone() }));
                c.kept = Bool::and(&[&c.kept, &b.b]);
            }
        }
        Some(Rows { fault, cands, grouped })
    }

    fn query_finish(&self, ex: &Ex, q: &QueryIr, rows: Rows) -> Option<Node> {
        let enc = ex.enc;
        let vals = &enc.vals;
        let mut cands = rows.cands;
        if !rows.grouped {
            // Steps are distinct, so the first stable key decides the order.
            match q.stable_tie_breakers.first() {
                None => {}
                Some(k) if k.key == StableKeyIr::Step && k.alias == q.from.alias => {
                    if k.direction == OrderDirectionIr::Desc {
                        cands.reverse();
                    }
                }
                Some(_) => {
                    enc.approximate("bindings ordered by position");
                    return None;
                }
            }
        }
        let missing = Node::Leaf(vals.ok(vals.missing_v()));
        match q.select.mode {
            SelectModeIr::All | SelectModeIr::Distinct => {
                enc.approximate("ALL and DISTINCT bindings");
                None
            }
            // Only the first kept row is projected.
            SelectModeIr::Latest | SelectModeIr::First => {
                let mut acc = missing;
                for c in cands.iter().rev() {
                    let n = select_node(ex, &q.select.value, &c.scope);
                    acc = ite_node(enc, &c.kept, &n, &acc);
                }
                Some(faulted(&rows.fault, acc))
            }
            // Every kept row is projected, then at most one may remain.
            SelectModeIr::Scalar => {
                let mut fault = rows.fault;
                let mut acc = missing;
                let nodes: Vec<Node> = cands.iter().map(|c| select_node(ex, &q.select.value, &c.scope)).collect();
                for (c, n) in cands.iter().zip(&nodes) {
                    fault = fault.then(&gate(&c.kept, &node_fault(n)));
                }
                let count = count(&cands);
                fault = fault.then(&Fault { missing: Bool::from_bool(false), error: count.gt(Int::from_i64(1)) });
                for (c, n) in cands.iter().zip(&nodes).rev() {
                    acc = ite_node(enc, &c.kept, n, &acc);
                }
                Some(faulted(&fault, acc))
            }
        }
    }
}

impl Bindings for Bounded<'_> {
    fn value(&self, ex: &Ex, name: &str) -> Node {
        if let Some(n) = self.values.borrow().get(name) {
            return n.clone();
        }
        if !self.active.borrow_mut().insert(name.to_string()) {
            return Node::Leaf(ex.enc.vals.fault_error());
        }
        let node = match self.bindings.iter().find(|b| b.name == name) {
            None => Node::Leaf(ex.enc.vals.fault_error()),
            Some(b) => self
                .query_rows(ex, &b.query)
                .and_then(|rows| self.query_finish(ex, &b.query, rows))
                .unwrap_or_else(|| self.fallback.value(ex, name)),
        };
        self.active.borrow_mut().remove(name);
        self.values.borrow_mut().insert(name.to_string(), node.clone());
        node
    }

    fn exists(&self, ex: &Ex, name: &str) -> SymBool {
        if let Some(b) = self.exists.borrow().get(name) {
            return b.clone();
        }
        let vals = &ex.enc.vals;
        let result = match self.bindings.iter().find(|b| b.name == name) {
            None => vals.boolean(&vals.fault_error()),
            // A scalar query has no row notion: `present(value)`.
            Some(b) if b.query.select.mode == SelectModeIr::Scalar => {
                let node = self.value(ex, name);
                let f = node_fault(&node);
                let present = match &node {
                    Node::Leaf(v) => vals.present(&v.v),
                    Node::Arr(a) => Bool::and(&[&a.present, &nonempty(a)]),
                    Node::Rec { present, .. } => present.clone(),
                };
                SymBool { b: present, missing: f.missing, error: f.error }
            }
            Some(b) => {
                if !self.active.borrow_mut().insert(name.to_string()) {
                    return vals.boolean(&vals.fault_error());
                }
                let rows = self.query_rows(ex, &b.query);
                self.active.borrow_mut().remove(name);
                match rows {
                    Some(rows) => SymBool {
                        b: Bool::or(&rows.cands.iter().map(|c| &c.kept).collect::<Vec<_>>()),
                        missing: rows.fault.missing,
                        error: rows.fault.error,
                    },
                    None => self.fallback.exists(ex, name),
                }
            }
        };
        self.exists.borrow_mut().insert(name.to_string(), result.clone());
        result
    }
}

/// `aggregate(function, values, count)` over the kept candidates: argument
/// faults in row order, then the per-value number checks in row order.
fn aggregate(ex: &Ex, function: AggregateIr, argument: Option<&ExprIr>, cands: &[Cand]) -> (SymVal, Fault) {
    let vals = &ex.enc.vals;
    let mut fault = Fault::none();
    let mut values = Vec::new();
    match argument {
        Some(arg) => {
            for c in cands {
                let v = ex.scalar(&ex.eval(arg, &c.scope));
                fault = fault.then(&gate(&c.kept, &Fault::of(&v)));
                values.push(v);
            }
        }
        None if function != AggregateIr::Count => return (vals.fault_error(), error_fault()),
        None => {}
    }
    if function == AggregateIr::Count {
        return (vals.ok(vals.num_v(&count(cands).to_real())), fault);
    }
    for (c, v) in cands.iter().zip(&values) {
        let missing = vals.is_missing(&v.v);
        let error = Bool::or(&[&missing, &vals.is_num(&v.v)]).not();
        fault = fault.then(&gate(&c.kept, &Fault { missing, error }));
    }
    let value = match function {
        AggregateIr::Count => unreachable!(),
        AggregateIr::Sum => {
            let zero = Real::from_rational(0, 1);
            let terms: Vec<Real> =
                cands.iter().zip(&values).map(|(c, v)| c.kept.ite(&vals.get_num(&v.v), &zero)).collect();
            let sum = if terms.is_empty() { zero } else { Real::add(&terms) };
            vals.num_v(&sum)
        }
        AggregateIr::Min | AggregateIr::Max => {
            let mut acc = vals.missing_v();
            for (c, v) in cands.iter().zip(&values) {
                let (x, best) = (vals.get_num(&v.v), vals.get_num(&acc));
                let better = if function == AggregateIr::Min { x.lt(&best) } else { x.gt(&best) };
                let take = Bool::and(&[&c.kept, &Bool::or(&[&vals.is_missing(&acc), &better])]);
                acc = take.ite(&vals.num_v(&x), &acc);
            }
            acc
        }
    };
    (vals.ok(value), fault)
}

fn collect_aggregates(e: &ExprIr, out: &mut Vec<ExprIr>) {
    match e {
        ExprIr::Aggregate { .. } => {
            if !out.contains(e) {
                out.push(e.clone());
            }
        }
        ExprIr::Array { items } => items.iter().for_each(|i| collect_aggregates(i, out)),
        ExprIr::Record { fields } => fields.iter().for_each(|f| collect_aggregates(&f.value, out)),
        ExprIr::Unary { expr, .. } => collect_aggregates(expr, out),
        ExprIr::Binary { left, right, .. } => {
            collect_aggregates(left, out);
            collect_aggregates(right, out);
        }
        ExprIr::CollectionQuantifier { collection, predicate, .. } => {
            collect_aggregates(collection, out);
            collect_aggregates(predicate, out);
        }
        ExprIr::Literal { .. } | ExprIr::Path { .. } => {}
    }
}

fn count(cands: &[Cand]) -> Int {
    let terms: Vec<Int> = cands.iter().map(|c| c.kept.ite(&Int::from_i64(1), &Int::from_i64(0))).collect();
    if terms.is_empty() { Int::from_i64(0) } else { Int::add(&terms) }
}

fn error_fault() -> Fault {
    Fault { missing: Bool::from_bool(false), error: Bool::from_bool(true) }
}

/// `f` when `cond` holds, otherwise no fault.
fn gate(cond: &Bool, f: &Fault) -> Fault {
    Fault { missing: Bool::and(&[cond, &f.missing]), error: Bool::and(&[cond, &f.error]) }
}

fn node_fault(n: &Node) -> Fault {
    match n {
        Node::Leaf(v) => Fault::of(v),
        Node::Arr(a) => a.fault.clone(),
        Node::Rec { fault, .. } => fault.clone(),
    }
}

fn nonempty(a: &SymArr) -> Bool {
    match &a.kind {
        ArrKind::Items(items) => Bool::or(&items.iter().map(|i| &i.active).collect::<Vec<_>>()),
        ArrKind::Opaque { nonempty, .. } => nonempty.clone(),
    }
}

fn ite_fault(c: &Bool, a: &Fault, b: &Fault) -> Fault {
    Fault { missing: c.ite(&a.missing, &b.missing), error: c.ite(&a.error, &b.error) }
}

/// The SELECT value of one row as a tree, so later paths can reach into it.
fn select_node(ex: &Ex, e: &ExprIr, scope: &Scope) -> Node {
    if let ExprIr::Path { root: PathRootIr::Alias(a), segments } = e {
        if let Some(n) = scope.aliases.get(a) {
            return node_path(ex, n, segments);
        }
    }
    match ex.eval(e, scope) {
        Sym::Val(v) => Node::Leaf(v),
        Sym::Arr(a) => Node::Arr(a),
        Sym::Rec { fault, present } => {
            ex.enc.approximate("bindings selecting a computed record");
            Node::Rec { fault, present, fields: BTreeMap::new() }
        }
    }
}

/// `Value::path` that keeps subtrees intact.
fn node_path(ex: &Ex, node: &Node, segments: &[String]) -> Node {
    let vals = &ex.enc.vals;
    let Some((head, rest)) = segments.split_first() else {
        return node.clone();
    };
    match node {
        Node::Rec { fault, present, fields } => {
            let child = match fields.get(head) {
                Some(c) => node_path(ex, c, rest),
                None => Node::Leaf(vals.ok(vals.missing_v())),
            };
            faulted(fault, absent_unless(ex.enc, present, child))
        }
        _ => match ex.path(node, segments) {
            Sym::Val(v) => Node::Leaf(v),
            Sym::Arr(a) => Node::Arr(a),
            Sym::Rec { fault, present } => Node::Rec { fault, present, fields: BTreeMap::new() },
        },
    }
}

/// `child` when `present`, otherwise the Missing value.
fn absent_unless(enc: &Encoder, present: &Bool, child: Node) -> Node {
    let vals = &enc.vals;
    match child {
        Node::Leaf(v) => Node::Leaf(SymVal::ite(present, &v, &vals.ok(vals.missing_v()))),
        Node::Arr(mut a) => {
            a.fault = gate(present, &a.fault);
            a.present = Bool::and(&[present, &a.present]);
            Node::Arr(a)
        }
        Node::Rec { fault, present: p, fields } => {
            Node::Rec { fault: gate(present, &fault), present: Bool::and(&[present, &p]), fields }
        }
    }
}

/// `if c then a else b` over trees. Rows of one stream share a shape; a leaf
/// facing a record or array is the Missing value (no row).
fn ite_node(enc: &Encoder, c: &Bool, a: &Node, b: &Node) -> Node {
    let vals = &enc.vals;
    match (a, b) {
        (Node::Leaf(x), Node::Leaf(y)) => Node::Leaf(SymVal::ite(c, x, y)),
        (Node::Rec { fault: fa, present: pa, fields: xa }, Node::Rec { fault: fb, present: pb, fields: xb }) => {
            let missing = Node::Leaf(vals.ok(vals.missing_v()));
            let keys: BTreeSet<&String> = xa.keys().chain(xb.keys()).collect();
            let fields = keys
                .into_iter()
                .map(|k| {
                    let (x, y) = (xa.get(k).unwrap_or(&missing), xb.get(k).unwrap_or(&missing));
                    (k.clone(), ite_node(enc, c, x, y))
                })
                .collect();
            Node::Rec { fault: ite_fault(c, fa, fb), present: c.ite(pa, pb), fields }
        }
        (Node::Arr(x), Node::Arr(y)) => match (&x.kind, &y.kind) {
            (ArrKind::Items(xi), ArrKind::Items(yi)) => {
                let off = Item { active: Bool::from_bool(false), v: vals.ok(vals.missing_v()) };
                let items = (0..xi.len().max(yi.len()))
                    .map(|i| {
                        let (p, q) = (xi.get(i).unwrap_or(&off), yi.get(i).unwrap_or(&off));
                        Item { active: c.ite(&p.active, &q.active), v: SymVal::ite(c, &p.v, &q.v) }
                    })
                    .collect();
                Node::Arr(SymArr {
                    fault: ite_fault(c, &x.fault, &y.fault),
                    present: c.ite(&x.present, &y.present),
                    kind: ArrKind::Items(items),
                })
            }
            _ => {
                enc.approximate("bindings selecting arrays of unknown contents");
                a.clone()
            }
        },
        (Node::Rec { fault, present, fields }, Node::Leaf(y)) => Node::Rec {
            fault: ite_fault(c, fault, &Fault::of(y)),
            present: Bool::and(&[c, present]),
            fields: fields.clone(),
        },
        (Node::Leaf(_), Node::Rec { .. } | Node::Arr(_)) => ite_node(enc, &c.not(), b, a),
        (Node::Arr(x), Node::Leaf(y)) => {
            let mut x = x.clone();
            x.fault = ite_fault(c, &x.fault, &Fault::of(y));
            x.present = Bool::and(&[c, &x.present]);
            Node::Arr(x)
        }
        _ => {
            enc.approximate("bindings whose rows differ in shape");
            Node::Leaf(with_fault(&node_fault(a), enc.unknown("row")))
        }
    }
}
