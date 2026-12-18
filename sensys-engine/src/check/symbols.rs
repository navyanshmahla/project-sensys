//! Symbolic event, environment and row trees built from the tool and
//! environment schemas. Records are flattened statically: a path is resolved
//! against the tree, so the solver only sees scalars.
use super::val::{SymVal, Vals};
use crate::policy_ir::{
    CompiledPolicyProgramIr, ExprIr, FieldSchemaIr, HistoricalStatusIr, ToolSchemaIr, TypeIr,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use z3::ast::{Bool, Datatype, Int, Real, String as ZString};
use z3::FuncDecl;

/// Symbolic fault pair; at most one holds.
#[derive(Clone, Debug)]
pub(crate) struct Fault {
    pub missing: Bool,
    pub error: Bool,
}

impl Fault {
    pub fn none() -> Self {
        Self { missing: Bool::from_bool(false), error: Bool::from_bool(false) }
    }
    pub fn any(&self) -> Bool {
        Bool::or(&[&self.missing, &self.error])
    }
    /// `self` if it holds, otherwise `next`.
    pub fn then(&self, next: &Fault) -> Fault {
        let f = self.any();
        Fault { missing: f.ite(&self.missing, &next.missing), error: f.ite(&self.error, &next.error) }
    }
    pub fn of(v: &SymVal) -> Fault {
        Fault { missing: v.missing.clone(), error: v.error.clone() }
    }
}

/// An array slot: the value, and whether the slot is part of the array.
/// Literal arrays have every slot active; bounded arrays have a prefix.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub active: Bool,
    pub v: SymVal,
}

impl Item {
    pub fn fixed(v: SymVal) -> Self {
        Self { active: Bool::from_bool(true), v }
    }
}

/// Array contents: explicit items, or an opaque set given by a membership
/// predicate (arrays of unknown length in proof mode).
#[derive(Clone, Debug)]
pub(crate) enum ArrKind {
    Items(Vec<Item>),
    Opaque { member: std::rc::Rc<FuncDecl>, nonempty: Bool },
}

#[derive(Clone, Debug)]
pub(crate) struct SymArr {
    pub fault: Fault,
    /// False when the value is Missing (absent optional field).
    pub present: Bool,
    pub kind: ArrKind,
}

/// A symbolic value tree. Leaves carry their own faults; records and arrays
/// carry a fault and a presence flag (absent optional field = Missing).
#[derive(Clone, Debug)]
pub(crate) enum Node {
    Leaf(SymVal),
    Arr(SymArr),
    Rec { fault: Fault, present: Bool, fields: BTreeMap<String, Node> },
}

/// Shared encoder state for one check run.
pub(crate) struct Encoder<'p> {
    pub vals: Vals,
    pub program: &'p CompiledPolicyProgramIr,
    fresh: Cell<u64>,
    /// Side constraints that must hold in every query (well-formedness).
    pub facts: RefCell<Vec<Bool>>,
    /// Why the encoding over-approximates, if it does.
    pub approx: RefCell<BTreeSet<String>>,
    /// Bounded mode (examples): arrays of unknown length get this many slots
    /// and every leaf is concrete. `None`: proof mode.
    pub slots: Cell<Option<usize>>,
}

impl<'p> Encoder<'p> {
    pub fn new(program: &'p CompiledPolicyProgramIr) -> Self {
        Self {
            vals: Vals::new(),
            program,
            fresh: Cell::new(0),
            facts: RefCell::new(Vec::new()),
            approx: RefCell::new(BTreeSet::new()),
            slots: Cell::new(None),
        }
    }

    pub fn name(&self, hint: &str) -> String {
        let n = self.fresh.get();
        self.fresh.set(n + 1);
        format!("{hint}!{n}")
    }

    pub fn fact(&self, b: Bool) {
        self.facts.borrow_mut().push(b);
    }

    pub fn approximate(&self, reason: impl Into<String>) {
        self.approx.borrow_mut().insert(reason.into());
    }

    pub fn fresh_bool(&self, hint: &str) -> Bool {
        Bool::new_const(self.name(hint))
    }
    pub fn fresh_int(&self, hint: &str) -> Int {
        Int::new_const(self.name(hint))
    }
    pub fn fresh_real(&self, hint: &str) -> Real {
        Real::new_const(self.name(hint))
    }
    pub fn fresh_string(&self, hint: &str) -> ZString {
        ZString::new_const(self.name(hint))
    }
    pub fn fresh_val(&self, hint: &str) -> Datatype {
        self.vals.fresh(&self.name(hint))
    }

    /// A completely unconstrained result: any value, may be Missing or Error.
    pub fn unknown(&self, hint: &str) -> SymVal {
        let (m, e) = (self.fresh_bool(&format!("{hint}.m")), self.fresh_bool(&format!("{hint}.e")));
        self.fact(Bool::and(&[&m, &e]).not());
        SymVal { v: self.fresh_val(hint), missing: m, error: e }
    }

    /// A present value of the given schema type.
    pub fn typed(&self, hint: &str, ty: &TypeIr) -> Node {
        let vals = &self.vals;
        match ty {
            TypeIr::String => Node::Leaf(vals.ok(vals.str_v(&self.fresh_string(hint)))),
            TypeIr::Number => Node::Leaf(vals.ok(vals.num_v(&self.fresh_real(hint)))),
            TypeIr::Boolean => Node::Leaf(vals.ok(vals.bool_v(&self.fresh_bool(hint)))),
            TypeIr::Timestamp => Node::Leaf(vals.ok(vals.ts_v(&self.fresh_int(hint)))),
            TypeIr::Duration => Node::Leaf(vals.ok(vals.dur_v(&self.fresh_int(hint)))),
            TypeIr::Null => Node::Leaf(vals.ok(vals.null_v())),
            TypeIr::Any => {
                // Any JSON value except Missing; arrays/records collapse to
                // `compound`, which bounded mode excludes to stay concrete.
                let v = self.fresh_val(hint);
                self.fact(vals.is_missing(&v).not());
                if self.slots.get().is_some() {
                    self.fact(vals.is_compound(&v).not());
                }
                Node::Leaf(vals.ok(v))
            }
            TypeIr::Optional { inner } => self.optional(hint, self.typed(hint, inner)),
            TypeIr::Array { items } if self.slots.get().is_some() => {
                let k = self.slots.get().unwrap_or(0);
                let mut out = Vec::new();
                for i in 0..k {
                    let active = self.fresh_bool(&format!("{hint}[{i}].active"));
                    if let Some(prev) = out.last() {
                        let prev: &Item = prev;
                        self.fact(active.implies(&prev.active));
                    }
                    match self.typed(&format!("{hint}[{i}]"), items) {
                        Node::Leaf(v) => out.push(Item { active, v }),
                        _ => {
                            self.approximate(format!("`{hint}` is an array of records or arrays"));
                            return self.opaque(hint);
                        }
                    }
                }
                Node::Arr(SymArr { fault: Fault::none(), present: Bool::from_bool(true), kind: ArrKind::Items(out) })
            }
            TypeIr::Array { .. } => self.opaque(hint),
            TypeIr::Object { fields } => self.record(hint, fields),
        }
    }

    fn opaque(&self, hint: &str) -> Node {
        let vals = &self.vals;
        {
            {
                let member = FuncDecl::new(self.name(&format!("{hint}.member")), &[vals.sort()], &z3::Sort::bool());
                Node::Arr(SymArr {
                    fault: Fault::none(),
                    present: Bool::from_bool(true),
                    kind: ArrKind::Opaque { member: std::rc::Rc::new(member), nonempty: self.fresh_bool(&format!("{hint}.nonempty")) },
                })
            }
        }
    }

    pub fn record(&self, hint: &str, fields: &[FieldSchemaIr]) -> Node {
        let fields = fields
            .iter()
            .map(|f| (f.name.clone(), self.typed(&format!("{hint}.{}", f.name), &f.ty)))
            .collect();
        Node::Rec { fault: Fault::none(), present: Bool::from_bool(true), fields }
    }

    /// Present-or-Missing wrapper for an optional field.
    pub fn optional(&self, hint: &str, inner: Node) -> Node {
        let present = self.fresh_bool(&format!("{hint}.present"));
        match inner {
            Node::Leaf(v) => {
                let missing = self.vals.ok(self.vals.missing_v());
                Node::Leaf(SymVal::ite(&present, &v, &missing))
            }
            Node::Arr(mut a) => {
                a.present = Bool::and(&[&a.present, &present]);
                Node::Arr(a)
            }
            Node::Rec { fault, present: p, fields } => {
                Node::Rec { fault, present: Bool::and(&[&p, &present]), fields }
            }
        }
    }

    pub fn constant(&self, fields: Vec<(&str, Node)>) -> Node {
        Node::Rec {
            fault: Fault::none(),
            present: Bool::from_bool(true),
            fields: fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        }
    }

    fn string_leaf(&self, s: &str) -> Node {
        Node::Leaf(self.vals.ok(self.vals.str_v(&super::val::string_lit(s))))
    }
}

/// The symbolic proposed event for one tool, with handles on its core fields.
pub(crate) struct EventSyms {
    pub node: Node,
    pub step: Int,
    pub time: Int,
}

/// Builds the proposed event (`event`) for a tool. Admission guarantees a
/// schema-valid event: required args present with their declared types.
pub(crate) fn proposed_event(enc: &Encoder, tool: &ToolSchemaIr) -> EventSyms {
    let step = enc.fresh_int("event.step");
    let time = enc.fresh_int("event.metadata.timestamp");
    enc.fact(step.ge(Int::from_i64(0)));
    let vals = &enc.vals;
    let metadata = enc.constant(vec![
        ("agent_id", enc.typed("event.metadata.agent_id", &TypeIr::String)),
        ("run_id", enc.typed("event.metadata.run_id", &TypeIr::String)),
        ("timestamp", Node::Leaf(vals.ok(vals.ts_v(&time)))),
    ]);
    let node = enc.constant(vec![
        ("tool", enc.string_leaf(&tool.name)),
        ("status", enc.string_leaf("proposed")),
        ("step", Node::Leaf(vals.ok(vals.num_v(&step.to_real())))),
        ("tool_call_id", enc.typed("event.tool_call_id", &TypeIr::String)),
        ("args", enc.record("event.args", &tool.args)),
        ("metadata", metadata),
    ]);
    EventSyms { node, step, time }
}

/// A symbolic historical row of `tool` with `status`, as seen by an alias.
pub(crate) struct RowSyms {
    pub node: Node,
    pub step: Int,
    pub time: Int,
}

pub(crate) fn history_row(
    enc: &Encoder,
    hint: &str,
    tool: &ToolSchemaIr,
    status: HistoricalStatusIr,
) -> RowSyms {
    let step = enc.fresh_int(&format!("{hint}.step"));
    let time = enc.fresh_int(&format!("{hint}.time"));
    enc.fact(step.ge(Int::from_i64(0)));
    let vals = &enc.vals;
    let metadata = enc.constant(vec![
        ("agent_id", enc.typed(&format!("{hint}.metadata.agent_id"), &TypeIr::String)),
        ("run_id", enc.typed(&format!("{hint}.metadata.run_id"), &TypeIr::String)),
        ("timestamp", Node::Leaf(vals.ok(vals.ts_v(&time)))),
    ]);
    let mut fields = vec![
        ("tool", enc.string_leaf(&tool.name)),
        ("step", Node::Leaf(vals.ok(vals.num_v(&step.to_real())))),
        ("tool_call_id", enc.typed(&format!("{hint}.tool_call_id"), &TypeIr::String)),
        ("args", enc.record(&format!("{hint}.args"), &tool.args)),
        ("metadata", metadata),
    ];
    match status {
        HistoricalStatusIr::Completed => {
            fields.push(("status", enc.string_leaf("completed")));
            fields.push(("result", enc.record(&format!("{hint}.result"), &tool.result)));
        }
        HistoricalStatusIr::Failed => {
            fields.push(("status", enc.string_leaf("failed")));
            fields.push((
                "error",
                enc.typed(&format!("{hint}.error"), &TypeIr::Optional { inner: Box::new(TypeIr::Any) }),
            ));
        }
    }
    RowSyms { node: enc.constant(fields), step, time }
}

/// The environment: fields with a literal default are fixed to it, the rest
/// are free values of their declared type.
pub(crate) fn environment(enc: &Encoder) -> Node {
    let Some(schema) = &enc.program.environment else {
        return enc.constant(vec![]);
    };
    let mut fields = BTreeMap::new();
    for f in &schema.fields {
        let hint = format!("env.{}", f.name);
        let node = match f.default.as_ref().and_then(|d| constant_node(enc, d)) {
            Some(node) => node,
            None if f.default.is_some() => {
                enc.approximate(format!("default of `{}` is not a constant", hint));
                enc.typed(&hint, &f.ty)
            }
            None => enc.typed(&hint, &f.ty),
        };
        fields.insert(f.name.clone(), node);
    }
    Node::Rec { fault: Fault::none(), present: Bool::from_bool(true), fields }
}

/// Literal defaults: scalars, arrays and records of literals.
fn constant_node(enc: &Encoder, e: &ExprIr) -> Option<Node> {
    match e {
        ExprIr::Literal { value } => Some(Node::Leaf(enc.vals.literal(value))),
        ExprIr::Array { items } => {
            let items = items
                .iter()
                .map(|i| match constant_node(enc, i)? {
                    Node::Leaf(v) => Some(Item::fixed(v)),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Node::Arr(SymArr {
                fault: Fault::none(),
                present: Bool::from_bool(true),
                kind: ArrKind::Items(items),
            }))
        }
        ExprIr::Record { fields } => {
            let fields = fields
                .iter()
                .map(|f| Some((f.name.clone(), constant_node(enc, &f.value)?)))
                .collect::<Option<BTreeMap<_, _>>>()?;
            Some(Node::Rec { fault: Fault::none(), present: Bool::from_bool(true), fields })
        }
        ExprIr::Unary { op: crate::policy_ir::UnaryOpIr::Negate, expr } => match constant_node(enc, expr)? {
            Node::Leaf(v) => Some(Node::Leaf(enc.vals.unary(crate::policy_ir::UnaryOpIr::Negate, &v))),
            _ => None,
        },
        _ => None,
    }
}
