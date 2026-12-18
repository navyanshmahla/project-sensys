//! Symbolic values. `Val` mirrors the scalar part of the reference evaluator's
//! `Value` and `SymVal` mirrors its `Result<Value, Fault>`; every operator below
//! follows `optimizer/reference/value.rs` case for case.
use crate::policy_ir::{BinaryOpIr, LiteralIr, UnaryOpIr};
use num_bigint::BigInt;
use z3::ast::{Ast, Bool, Datatype, Int, Real, String as ZString};
use z3::{DatatypeAccessor, DatatypeBuilder, DatatypeSort, Model, Sort};

const MISSING: usize = 0;
const NULL: usize = 1;
const BOOLEAN: usize = 2;
const NUMBER: usize = 3;
const STRING: usize = 4;
const TIMESTAMP: usize = 5;
const DURATION: usize = 6;
const COMPOUND: usize = 7;

/// The `Val` datatype: missing | null | bool(Bool) | num(Real) | str(String)
/// | ts(Int) | dur(Int) | compound(Int). Timestamps and durations are
/// nanoseconds. `compound` stands for an array or record used where a scalar
/// is expected: no scalar operator accepts it and it never equals a scalar.
pub(crate) struct Vals {
    dt: DatatypeSort,
}

/// A symbolic `Result<Value, Fault>`. At most one of `missing`/`error` holds;
/// `v` is meaningless when either does.
#[derive(Clone, Debug)]
pub(crate) struct SymVal {
    pub v: Datatype,
    pub missing: Bool,
    pub error: Bool,
}

/// A symbolic `Result<bool, Fault>`, the result of `Value::boolean()`.
#[derive(Clone, Debug)]
pub(crate) struct SymBool {
    pub b: Bool,
    pub missing: Bool,
    pub error: Bool,
}

fn or2(a: &Bool, b: &Bool) -> Bool {
    Bool::or(&[a, b])
}

fn and2(a: &Bool, b: &Bool) -> Bool {
    Bool::and(&[a, b])
}

fn tt() -> Bool {
    Bool::from_bool(true)
}

fn ff() -> Bool {
    Bool::from_bool(false)
}

impl SymVal {
    pub fn fault(&self) -> Bool {
        or2(&self.missing, &self.error)
    }

    /// `self` if it faulted, otherwise `next` (left-to-right fault priority).
    pub fn then(&self, next: &SymVal) -> SymVal {
        let f = self.fault();
        SymVal {
            v: next.v.clone(),
            missing: f.ite(&self.missing, &next.missing),
            error: f.ite(&self.error, &next.error),
        }
    }

    pub fn ite(cond: &Bool, a: &SymVal, b: &SymVal) -> SymVal {
        SymVal {
            v: cond.ite(&a.v, &b.v),
            missing: cond.ite(&a.missing, &b.missing),
            error: cond.ite(&a.error, &b.error),
        }
    }
}

impl SymBool {
    pub fn fault(&self) -> Bool {
        or2(&self.missing, &self.error)
    }
}

impl Vals {
    pub fn new() -> Self {
        let dt = DatatypeBuilder::new("Val")
            .variant("missing", vec![])
            .variant("null", vec![])
            .variant("bool", vec![("b", DatatypeAccessor::sort(Sort::bool()))])
            .variant("num", vec![("n", DatatypeAccessor::sort(Sort::real()))])
            .variant("str", vec![("s", DatatypeAccessor::sort(Sort::string()))])
            .variant("ts", vec![("t", DatatypeAccessor::sort(Sort::int()))])
            .variant("dur", vec![("d", DatatypeAccessor::sort(Sort::int()))])
            .variant("compound", vec![("c", DatatypeAccessor::sort(Sort::int()))])
            .finish()
            .expect("Val datatype");
        Self { dt }
    }

    pub fn sort(&self) -> &Sort {
        &self.dt.sort
    }

    fn mk(&self, k: usize, args: &[&dyn Ast]) -> Datatype {
        self.dt.variants[k]
            .constructor
            .apply(args)
            .as_datatype()
            .expect("Val constructor")
    }

    fn is(&self, k: usize, v: &Datatype) -> Bool {
        self.dt.variants[k].tester.apply(&[v]).as_bool().expect("tester")
    }

    pub fn missing_v(&self) -> Datatype {
        self.mk(MISSING, &[])
    }
    pub fn null_v(&self) -> Datatype {
        self.mk(NULL, &[])
    }
    pub fn bool_v(&self, b: &Bool) -> Datatype {
        self.mk(BOOLEAN, &[b])
    }
    pub fn num_v(&self, n: &Real) -> Datatype {
        self.mk(NUMBER, &[n])
    }
    pub fn str_v(&self, s: &ZString) -> Datatype {
        self.mk(STRING, &[s])
    }
    pub fn ts_v(&self, t: &Int) -> Datatype {
        self.mk(TIMESTAMP, &[t])
    }
    pub fn dur_v(&self, d: &Int) -> Datatype {
        self.mk(DURATION, &[d])
    }

    pub fn compound_v(&self, id: &Int) -> Datatype {
        self.mk(COMPOUND, &[id])
    }

    pub fn is_missing(&self, v: &Datatype) -> Bool {
        self.is(MISSING, v)
    }
    pub fn is_bool(&self, v: &Datatype) -> Bool {
        self.is(BOOLEAN, v)
    }
    pub fn is_num(&self, v: &Datatype) -> Bool {
        self.is(NUMBER, v)
    }
    pub fn is_str(&self, v: &Datatype) -> Bool {
        self.is(STRING, v)
    }
    pub fn is_ts(&self, v: &Datatype) -> Bool {
        self.is(TIMESTAMP, v)
    }
    pub fn is_dur(&self, v: &Datatype) -> Bool {
        self.is(DURATION, v)
    }
    pub fn is_compound(&self, v: &Datatype) -> Bool {
        self.is(COMPOUND, v)
    }

    pub fn get_bool(&self, v: &Datatype) -> Bool {
        self.dt.variants[BOOLEAN].accessors[0].apply(&[v]).as_bool().unwrap()
    }
    pub fn get_num(&self, v: &Datatype) -> Real {
        self.dt.variants[NUMBER].accessors[0].apply(&[v]).as_real().unwrap()
    }
    pub fn get_str(&self, v: &Datatype) -> ZString {
        self.dt.variants[STRING].accessors[0].apply(&[v]).as_string().unwrap()
    }
    pub fn get_ts(&self, v: &Datatype) -> Int {
        self.dt.variants[TIMESTAMP].accessors[0].apply(&[v]).as_int().unwrap()
    }
    pub fn get_dur(&self, v: &Datatype) -> Int {
        self.dt.variants[DURATION].accessors[0].apply(&[v]).as_int().unwrap()
    }

    pub fn fresh(&self, name: &str) -> Datatype {
        Datatype::new_const(name, &self.dt.sort)
    }

    // ---- SymVal constructors ----

    pub fn ok(&self, v: Datatype) -> SymVal {
        SymVal { v, missing: ff(), error: ff() }
    }
    pub fn fault_missing(&self) -> SymVal {
        SymVal { v: self.missing_v(), missing: tt(), error: ff() }
    }
    pub fn fault_error(&self) -> SymVal {
        SymVal { v: self.missing_v(), missing: ff(), error: tt() }
    }
    fn ok_bool(&self, b: &Bool) -> SymVal {
        self.ok(self.bool_v(b))
    }
    /// `ok(v)` when `valid`, otherwise an evaluation error.
    fn checked(&self, valid: &Bool, v: Datatype) -> SymVal {
        SymVal::ite(valid, &self.ok(v), &self.fault_error())
    }

    pub fn literal(&self, value: &LiteralIr) -> SymVal {
        match value {
            LiteralIr::String(s) => self.ok(self.str_v(&string_lit(s))),
            LiteralIr::Number(n) => match real_lit(&n.numerator, &n.denominator) {
                Some(r) => self.ok(self.num_v(&r)),
                None => self.fault_error(),
            },
            LiteralIr::Duration { nanoseconds } => match nanoseconds.parse::<BigInt>() {
                Ok(n) => self.ok(self.dur_v(&int_lit(&n))),
                Err(_) => self.fault_error(),
            },
            LiteralIr::Boolean(b) => self.ok_bool(&Bool::from_bool(*b)),
            LiteralIr::Null => self.ok(self.null_v()),
        }
    }

    // ---- reference `Value::required` / `Value::boolean` ----

    pub fn required(&self, x: &SymVal) -> SymVal {
        let absent = and2(&x.fault().not(), &self.is_missing(&x.v));
        SymVal { v: x.v.clone(), missing: or2(&x.missing, &absent), error: x.error.clone() }
    }

    pub fn boolean(&self, x: &SymVal) -> SymBool {
        let r = self.required(x);
        let bad = and2(&r.fault().not(), &self.is_bool(&r.v).not());
        SymBool {
            b: and2(&self.is_bool(&r.v), &self.get_bool(&r.v)),
            missing: r.missing.clone(),
            error: or2(&r.error, &bad),
        }
    }

    pub fn from_bool(&self, b: &SymBool) -> SymVal {
        SymVal { v: self.bool_v(&b.b), missing: b.missing.clone(), error: b.error.clone() }
    }

    /// `present()` for scalars: everything but Missing (arrays are handled by callers).
    pub fn present(&self, v: &Datatype) -> Bool {
        self.is_missing(v).not()
    }

    // ---- reference `unary` ----

    pub fn unary(&self, op: UnaryOpIr, x: &SymVal) -> SymVal {
        use UnaryOpIr::*;
        if matches!(op, Exists | NotExists) {
            let p = self.present(&x.v);
            let b = if op == Exists { p } else { p.not() };
            return x.then(&self.ok_bool(&b));
        }
        let r = self.required(x);
        let result = match op {
            Not => self.checked(&self.is_bool(&r.v), self.bool_v(&self.get_bool(&r.v).not())),
            Negate => self.checked(&self.is_num(&r.v), self.num_v(&self.get_num(&r.v).unary_minus())),
            Positive => self.checked(&self.is_num(&r.v), r.v.clone()),
            Exists | NotExists => unreachable!(),
        };
        r.then(&result)
    }

    // ---- reference `binary` (strict: both operands evaluated) ----

    /// Faults in order: left, left Missing, right, right Missing, then the
    /// operator's own result. `In`/`NotIn` are not scalar operators; see `expr`.
    pub fn binary(&self, op: BinaryOpIr, l: &SymVal, r: &SymVal) -> SymVal {
        let lr = self.required(l);
        let rr = self.required(r);
        lr.then(&rr).then(&self.op(op, &l.v, &r.v))
    }

    fn op(&self, op: BinaryOpIr, a: &Datatype, b: &Datatype) -> SymVal {
        use BinaryOpIr::*;
        let both = |k: fn(&Vals, &Datatype) -> Bool| and2(&k(self, a), &k(self, b));
        match op {
            Eq => self.ok_bool(&a.eq(b)),
            Neq => self.ok_bool(&a.eq(b).not()),
            Gt | Gte | Lt | Lte => {
                let (an, bn) = (self.get_num(a), self.get_num(b));
                let (as_, bs) = (self.get_str(a), self.get_str(b));
                let (at, bt) = (self.get_ts(a), self.get_ts(b));
                let (ad, bd) = (self.get_dur(a), self.get_dur(b));
                let cmp = |num: Bool, s: Bool, t: Bool, d: Bool| {
                    both(Vals::is_num).ite(
                        &num,
                        &both(Vals::is_str).ite(&s, &both(Vals::is_ts).ite(&t, &d)),
                    )
                };
                let result = match op {
                    Gt => cmp(an.gt(&bn), bs.str_lt(&as_), at.gt(&bt), ad.gt(&bd)),
                    Gte => cmp(an.ge(&bn), bs.str_le(&as_), at.ge(&bt), ad.ge(&bd)),
                    Lt => cmp(an.lt(&bn), as_.str_lt(&bs), at.lt(&bt), ad.lt(&bd)),
                    Lte => cmp(an.le(&bn), as_.str_le(&bs), at.le(&bt), ad.le(&bd)),
                    _ => unreachable!(),
                };
                let valid = Bool::or(&[
                    both(Vals::is_num),
                    both(Vals::is_str),
                    both(Vals::is_ts),
                    both(Vals::is_dur),
                ]);
                self.checked(&valid, self.bool_v(&result))
            }
            Add => {
                let nn = both(Vals::is_num);
                let td = and2(&self.is_ts(a), &self.is_dur(b));
                let dt = and2(&self.is_dur(a), &self.is_ts(b));
                let dd = both(Vals::is_dur);
                let v = nn.ite(
                    &self.num_v(&Real::add(&[self.get_num(a), self.get_num(b)])),
                    &td.ite(
                        &self.ts_v(&Int::add(&[self.get_ts(a), self.get_dur(b)])),
                        &dt.ite(
                            &self.ts_v(&Int::add(&[self.get_dur(a), self.get_ts(b)])),
                            &self.dur_v(&Int::add(&[self.get_dur(a), self.get_dur(b)])),
                        ),
                    ),
                );
                self.checked(&Bool::or(&[nn, td, dt, dd]), v)
            }
            Subtract => {
                let nn = both(Vals::is_num);
                let td = and2(&self.is_ts(a), &self.is_dur(b));
                let tt_ = both(Vals::is_ts);
                let dd = both(Vals::is_dur);
                let v = nn.ite(
                    &self.num_v(&Real::sub(&[self.get_num(a), self.get_num(b)])),
                    &td.ite(
                        &self.ts_v(&Int::sub(&[self.get_ts(a), self.get_dur(b)])),
                        &tt_.ite(
                            &self.dur_v(&Int::sub(&[self.get_ts(a), self.get_ts(b)])),
                            &self.dur_v(&Int::sub(&[self.get_dur(a), self.get_dur(b)])),
                        ),
                    ),
                );
                self.checked(&Bool::or(&[nn, td, tt_, dd]), v)
            }
            Multiply => self.checked(
                &both(Vals::is_num),
                self.num_v(&Real::mul(&[self.get_num(a), self.get_num(b)])),
            ),
            Divide => {
                let nn = both(Vals::is_num);
                let zero = self.get_num(b).eq(Real::from_rational(0, 1));
                let quotient = self.ok(self.num_v(&self.get_num(a).div(&self.get_num(b))));
                SymVal::ite(&and2(&nn, &zero.not()), &quotient, &self.fault_error())
            }
            And | Or => {
                let bb = both(Vals::is_bool);
                let (x, y) = (self.get_bool(a), self.get_bool(b));
                let v = if op == And { and2(&x, &y) } else { or2(&x, &y) };
                self.checked(&bb, self.bool_v(&v))
            }
            In | NotIn => unreachable!("membership is encoded in expr"),
        }
    }

    // ---- model readback ----

    /// Reads a concrete scalar back from a model.
    pub fn decode(&self, model: &Model, v: &Datatype) -> Concrete {
        let v = model.eval(v, true).expect("model eval");
        let holds = |k: usize| {
            model.eval(&self.is(k, &v), true).and_then(|b| b.as_bool()).unwrap_or(false)
        };
        if holds(MISSING) {
            Concrete::Missing
        } else if holds(NULL) {
            Concrete::Null
        } else if holds(BOOLEAN) {
            Concrete::Bool(model_bool(model, &self.get_bool(&v)))
        } else if holds(NUMBER) {
            let (n, d) = model_real(model, &self.get_num(&v));
            Concrete::Number(n, d)
        } else if holds(STRING) {
            Concrete::String(model_string(model, &self.get_str(&v)))
        } else if holds(TIMESTAMP) {
            Concrete::Timestamp(model_int(model, &self.get_ts(&v)))
        } else if holds(DURATION) {
            Concrete::Duration(model_int(model, &self.get_dur(&v)))
        } else {
            Concrete::Compound
        }
    }
}

/// A concrete scalar read from a model. Numbers are reduced fractions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Concrete {
    Missing,
    Null,
    Bool(bool),
    Number(BigInt, BigInt),
    String(String),
    Timestamp(BigInt),
    Duration(BigInt),
    Compound,
}

impl Concrete {
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Concrete::Missing => json!({"missing": true}),
            Concrete::Null => serde_json::Value::Null,
            Concrete::Bool(b) => json!(b),
            Concrete::Number(n, d) if *d == BigInt::from(1) => match n.to_string().parse::<i64>() {
                Ok(i) => json!(i),
                Err(_) => json!(n.to_string()),
            },
            Concrete::Number(n, d) => json!(format!("{n}/{d}")),
            Concrete::String(s) => json!(s),
            Concrete::Timestamp(t) => json!({"timestamp_ns": t.to_string()}),
            Concrete::Duration(d) => json!({"duration_ns": d.to_string()}),
            Concrete::Compound => json!({"compound": true}),
        }
    }

    #[cfg(test)]
    pub fn to_value(&self) -> crate::optimizer::reference::Value {
        use crate::optimizer::reference::{Exact, Value};
        match self {
            Concrete::Missing => Value::Missing,
            Concrete::Null => Value::Null,
            Concrete::Bool(b) => Value::Boolean(*b),
            Concrete::Number(n, d) => Value::Number(Exact::new(n.clone(), d.clone()).unwrap()),
            Concrete::String(s) => Value::String(s.clone()),
            Concrete::Timestamp(t) => Value::Timestamp(t.clone()),
            Concrete::Duration(d) => Value::Duration(d.clone()),
            Concrete::Compound => panic!("compound values have no scalar form"),
        }
    }
}

// ---- literal helpers ----

pub(crate) fn int_lit(n: &BigInt) -> Int {
    n.to_string().parse::<Int>().expect("integer literal")
}

pub(crate) fn real_lit(numerator: &str, denominator: &str) -> Option<Real> {
    let d = denominator.parse::<BigInt>().ok()?;
    let n = numerator.parse::<BigInt>().ok()?;
    if d == BigInt::from(0) {
        return None;
    }
    Real::from_rational_str(&n.to_string(), &d.to_string())
}

/// Z3 string literals interpret escapes, so encode everything outside
/// printable ASCII (and the backslash) as `\u{..}`.
pub(crate) fn string_lit(s: &str) -> ZString {
    let mut out = String::new();
    for c in s.chars() {
        if (' '..='~').contains(&c) && c != '\\' {
            out.push(c);
        } else {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        }
    }
    ZString::from(out.as_str())
}

// ---- model value helpers ----

pub(crate) fn model_bool(model: &Model, b: &Bool) -> bool {
    model.eval(b, true).and_then(|b| b.as_bool()).unwrap_or(false)
}

pub(crate) fn model_int(model: &Model, i: &Int) -> BigInt {
    let text = model.eval(i, true).expect("model eval").to_string();
    let (n, d) = parse_numeral(&text).expect("integer numeral");
    debug_assert_eq!(d, BigInt::from(1));
    n
}

pub(crate) fn model_real(model: &Model, r: &Real) -> (BigInt, BigInt) {
    let text = model.eval(r, true).expect("model eval").to_string();
    parse_numeral(&text).expect("real numeral")
}

pub(crate) fn model_string(model: &Model, s: &ZString) -> String {
    let raw = model.eval(s, true).and_then(|s| s.as_string()).unwrap_or_default();
    unescape(&raw)
}

/// Parses Z3 numerals: `5`, `(- 5)`, `2.5`, `(/ 1.0 2.0)`, `(- (/ 1.0 2.0))`.
pub(crate) fn parse_numeral(text: &str) -> Option<(BigInt, BigInt)> {
    let t = text.trim();
    if let Some(inner) = t.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        let inner = inner.trim();
        if let Some(rest) = inner.strip_prefix('-') {
            let (n, d) = parse_numeral(rest.trim())?;
            return Some((-n, d));
        }
        if let Some(rest) = inner.strip_prefix('/') {
            let (a, b) = split_args(rest.trim())?;
            let (an, ad) = parse_numeral(a)?;
            let (bn, bd) = parse_numeral(b)?;
            return Some(normalize(an * bd, ad * bn));
        }
        return None;
    }
    if let Some((whole, frac)) = t.split_once('.') {
        let scale = BigInt::from(10).pow(frac.len() as u32);
        let n = format!("{whole}{frac}").parse::<BigInt>().ok()?;
        return Some(normalize(n, scale));
    }
    Some((t.parse::<BigInt>().ok()?, BigInt::from(1)))
}

fn split_args(s: &str) -> Option<(&str, &str)> {
    let mut depth = 0i32;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ' ' if depth == 0 => return Some((&s[..i], s[i + 1..].trim())),
            _ => {}
        }
    }
    None
}

fn normalize(n: BigInt, d: BigInt) -> (BigInt, BigInt) {
    use num_integer::Integer;
    let g = n.gcd(&d);
    let (mut n, mut d) = (n / &g, d / &g);
    if d < BigInt::from(0) {
        n = -n;
        d = -d;
    }
    (n, d)
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("\\u{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 3..];
        match after.find('}').and_then(|j| {
            u32::from_str_radix(&after[..j], 16).ok().and_then(char::from_u32).map(|c| (c, j))
        }) {
            Some((c, j)) => {
                out.push(c);
                rest = &after[j + 1..];
            }
            None => {
                out.push_str("\\u{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::optimizer::reference::value::{binary, unary};
    use crate::optimizer::reference::{Fault, Value};
    use proptest::prelude::*;
    use z3::{SatResult, Solver};

    fn encode(vals: &Vals, v: &Value) -> SymVal {
        match v {
            Value::Missing => vals.ok(vals.missing_v()),
            Value::Null => vals.ok(vals.null_v()),
            Value::Boolean(b) => vals.ok(vals.bool_v(&Bool::from_bool(*b))),
            Value::Number(n) => vals.ok(vals.num_v(
                &real_lit(&n.numerator().to_string(), &n.denominator().to_string()).unwrap(),
            )),
            Value::String(s) => vals.ok(vals.str_v(&string_lit(s))),
            Value::Timestamp(t) => vals.ok(vals.ts_v(&int_lit(t))),
            Value::Duration(d) => vals.ok(vals.dur_v(&int_lit(d))),
            Value::Array(_) | Value::Record(_) => unreachable!(),
        }
    }

    #[derive(Debug, PartialEq)]
    enum Got {
        Value(Value),
        Missing,
        Error,
    }

    fn decode(vals: &Vals, s: &SymVal) -> Got {
        let solver = Solver::new();
        assert_eq!(solver.check(), SatResult::Sat);
        let model = solver.get_model().unwrap();
        if model_bool(&model, &s.missing) {
            Got::Missing
        } else if model_bool(&model, &s.error) {
            Got::Error
        } else {
            Got::Value(vals.decode(&model, &s.v).to_value())
        }
    }

    fn expected(r: Result<Value, Fault>) -> Got {
        match r {
            Ok(v) => Got::Value(v),
            Err(Fault::Missing) => Got::Missing,
            Err(Fault::Error(_)) => Got::Error,
        }
    }

    /// Tiny domains per kind so equal and same-kind operands are common.
    fn of_kind(kind: usize) -> BoxedStrategy<Value> {
        use crate::optimizer::reference::Exact;
        match kind {
            MISSING => Just(Value::Missing).boxed(),
            NULL => Just(Value::Null).boxed(),
            BOOLEAN => any::<bool>().prop_map(Value::Boolean).boxed(),
            NUMBER => (-2i64..3, 1i64..3)
                .prop_map(|(n, d)| Value::Number(Exact::new(n, d).unwrap()))
                .boxed(),
            STRING => prop_oneof![Just(""), Just("a"), Just("ab"), Just("b"), Just("é\\x")]
                .prop_map(|s| Value::String(s.into()))
                .boxed(),
            TIMESTAMP => (-2i64..3).prop_map(|t| Value::Timestamp(t.into())).boxed(),
            _ => (-2i64..3).prop_map(|d| Value::Duration(d.into())).boxed(),
        }
    }

    fn scalar() -> impl Strategy<Value = Value> {
        (0usize..7).prop_flat_map(of_kind)
    }

    /// Half the pairs share a kind; the rest are independent.
    fn pair() -> impl Strategy<Value = (Value, Value)> {
        prop_oneof![
            (scalar(), scalar()),
            (0usize..7).prop_flat_map(|k| (of_kind(k), of_kind(k))),
        ]
    }

    fn binary_op() -> impl Strategy<Value = BinaryOpIr> {
        use BinaryOpIr::*;
        prop_oneof![
            Just(Add),
            Just(Subtract),
            Just(Multiply),
            Just(Divide),
            Just(Eq),
            Just(Neq),
            Just(Gt),
            Just(Gte),
            Just(Lt),
            Just(Lte),
            Just(And),
            Just(Or),
        ]
    }

    fn unary_op() -> impl Strategy<Value = UnaryOpIr> {
        use UnaryOpIr::*;
        prop_oneof![Just(Not), Just(Negate), Just(Positive), Just(Exists), Just(NotExists)]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]

        #[test]
        fn binary_matches_reference(op in binary_op(), (l, r) in pair()) {
            let vals = Vals::new();
            let got = decode(&vals, &vals.binary(op, &encode(&vals, &l), &encode(&vals, &r)));
            prop_assert_eq!(got, expected(binary(op, l.clone(), r.clone())), "{:?} {:?} {:?}", op, l, r);
        }

        #[test]
        fn unary_matches_reference(op in unary_op(), x in scalar()) {
            let vals = Vals::new();
            let got = decode(&vals, &vals.unary(op, &encode(&vals, &x)));
            prop_assert_eq!(got, expected(unary(op, x.clone())), "{:?} {:?}", op, x);
        }

        #[test]
        fn boolean_matches_reference(x in scalar()) {
            let vals = Vals::new();
            let b = vals.boolean(&encode(&vals, &x));
            let got = decode(&vals, &vals.from_bool(&b));
            let want = expected(x.boolean().map(Value::Boolean));
            prop_assert_eq!(got, want, "{:?}", x);
        }
    }

    #[test]
    fn faults_propagate_left_first() {
        let vals = Vals::new();
        let one = vals.literal(&LiteralIr::Boolean(true));
        let got = decode(&vals, &vals.binary(BinaryOpIr::Add, &vals.fault_error(), &vals.fault_missing()));
        assert_eq!(got, Got::Error);
        let got = decode(&vals, &vals.binary(BinaryOpIr::Add, &vals.fault_missing(), &vals.fault_error()));
        assert_eq!(got, Got::Missing);
        let got = decode(&vals, &vals.binary(BinaryOpIr::Eq, &one, &vals.fault_error()));
        assert_eq!(got, Got::Error);
    }

    #[test]
    fn parses_numerals() {
        let p = |s: &str| parse_numeral(s).map(|(n, d)| (n.to_string(), d.to_string()));
        assert_eq!(p("5"), Some(("5".into(), "1".into())));
        assert_eq!(p("(- 5)"), Some(("-5".into(), "1".into())));
        assert_eq!(p("2.5"), Some(("5".into(), "2".into())));
        assert_eq!(p("(/ 1.0 2.0)"), Some(("1".into(), "2".into())));
        assert_eq!(p("(- (/ 3.0 4.0))"), Some(("-3".into(), "4".into())));
    }
}
