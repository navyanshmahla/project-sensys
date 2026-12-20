//! Extension points.
//!
//! The IR names outputs, aggregates and functions; this registry gives them
//! meaning. Adding one is one file implementing a trait plus one line in
//! `Registry::builtin`. Nothing outside an extension's file matches on its
//! name: the validator and evaluator only call these traits.
//!
//! Every method a backend might use for speed (`props`, `linear`) has a
//! conservative default, so an extension needs only its semantics. A checker
//! that does not know a function treats it as opaque and stays silent.

pub(crate) mod aggregate;
pub(crate) mod function;
pub(crate) mod output;

use crate::core_ir::value::{EvalResult, Exact, Value};
use crate::core_ir::ir::TypeIr;
use serde::Serialize;
use std::collections::BTreeMap;

use super::ir::{CoreExpr, ExtKind, ExtRef};

/// How emitted values of an output combine into one.
pub(crate) trait OutputKind: Send + Sync {
    fn name(&self) -> &'static str;
    fn version(&self) -> u32 {
        1
    }
    /// The type of values rules may emit.
    fn value_type(&self) -> TypeIr;
    /// Whether a declared value (case or default) is acceptable.
    fn validate(&self, value: &Value) -> Result<(), String>;
    /// Combine the values emitted by applicable rules, in rule order.
    /// `default` is used by convention when nothing was emitted.
    fn combine(&self, emitted: &[Value], default: &Value) -> Value;
    /// Algebraic facts backends may use. Unknown by default.
    fn props(&self) -> CombineProps {
        CombineProps::NONE
    }
    /// If the kind is an order where `combine` keeps the most severe value,
    /// each value's rank. The checker uses it to find rules that can never
    /// change the result; without it those warnings are skipped.
    fn severity(&self, _value: &Value) -> Option<i64> {
        None
    }
    /// A value as authors write it, for messages.
    fn render(&self, value: &Value) -> String {
        match value {
            Value::String(s) => s.clone(),
            other => format!("{other:?}"),
        }
    }
}

/// A function over the rows of a group.
pub(crate) trait AggregateFn: Send + Sync {
    fn name(&self) -> &'static str;
    fn version(&self) -> u32 {
        1
    }
    /// `values` holds the argument for each row, or `None` when the call has
    /// no argument. `rows` is the group size.
    fn eval(&self, values: Option<Vec<Value>>, rows: usize) -> EvalResult<Value>;
    /// The result's type, given the argument's (`None` without one). Used to
    /// type lets; unknown (`any`) by default.
    fn result_type(&self, _argument: Option<&TypeIr>) -> TypeIr {
        TypeIr::Any
    }
    /// Whether it can be maintained by adding and removing rows. Unknown by default.
    fn linear(&self) -> bool {
        false
    }
    /// For an aggregate that depends only on how many rows there are and on
    /// the sum of its argument: its value from those two, when every
    /// argument is a number. `sum` is `None` for a call without an argument.
    /// A runtime that keeps running totals answers with this instead of
    /// `eval`, so it must agree with `eval`. `None` (the default) means the
    /// rows are needed.
    fn given_totals(&self, _rows: usize, _sum: Option<&Exact>) -> Option<Value> {
        None
    }
}

/// A pure function of its arguments.
pub(crate) trait ScalarFn: Send + Sync {
    fn name(&self) -> &'static str;
    fn version(&self) -> u32 {
        1
    }
    fn arity(&self) -> std::ops::RangeInclusive<usize>;
    /// What a call must look like beyond its argument count, checked when
    /// a program is validated. Anything is fine by default.
    fn check(&self, _args: &[CoreExpr]) -> Result<(), String> {
        Ok(())
    }
    fn eval(&self, args: Vec<Value>) -> EvalResult<Value>;
    /// The result's type, given the arguments'. Unknown (`any`) by default.
    fn result_type(&self, _args: &[TypeIr]) -> TypeIr {
        TypeIr::Any
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct CombineProps {
    pub commutative: bool,
    pub associative: bool,
    pub idempotent: bool,
}

impl CombineProps {
    pub(crate) const NONE: Self = Self {
        commutative: false,
        associative: false,
        idempotent: false,
    };
}

/// The extensions a program may use. Deterministic: keyed and listed by name.
#[derive(Default)]
pub(crate) struct Registry {
    outputs: BTreeMap<&'static str, Box<dyn OutputKind>>,
    aggregates: BTreeMap<&'static str, Box<dyn AggregateFn>>,
    functions: BTreeMap<&'static str, Box<dyn ScalarFn>>,
}

impl Registry {
    pub(crate) fn empty() -> Self {
        Self::default()
    }

    /// Everything the engine ships with.
    pub(crate) fn builtin() -> Self {
        Self::empty()
            .with_output(output::decision::Decision)
            .with_aggregate(aggregate::builtin::Count)
            .with_aggregate(aggregate::builtin::Sum)
            .with_aggregate(aggregate::builtin::Min)
            .with_aggregate(aggregate::builtin::Max)
            .with_function(function::text::Matches::default())
            .with_function(function::text::Text)
    }

    pub(crate) fn with_output(mut self, ext: impl OutputKind + 'static) -> Self {
        let previous = self.outputs.insert(ext.name(), Box::new(ext));
        assert!(previous.is_none(), "output kind registered twice");
        self
    }

    pub(crate) fn with_aggregate(mut self, ext: impl AggregateFn + 'static) -> Self {
        let previous = self.aggregates.insert(ext.name(), Box::new(ext));
        assert!(previous.is_none(), "aggregate registered twice");
        self
    }

    pub(crate) fn with_function(mut self, ext: impl ScalarFn + 'static) -> Self {
        let previous = self.functions.insert(ext.name(), Box::new(ext));
        assert!(previous.is_none(), "function registered twice");
        self
    }

    pub(crate) fn output(&self, name: &str) -> Option<&dyn OutputKind> {
        self.outputs.get(name).map(Box::as_ref)
    }

    pub(crate) fn aggregate(&self, name: &str) -> Option<&dyn AggregateFn> {
        self.aggregates.get(name).map(Box::as_ref)
    }

    pub(crate) fn function(&self, name: &str) -> Option<&dyn ScalarFn> {
        self.functions.get(name).map(Box::as_ref)
    }

    /// The registered version of an extension, if it exists.
    pub(crate) fn version(&self, kind: ExtKind, name: &str) -> Option<u32> {
        match kind {
            ExtKind::Output => self.output(name).map(|e| e.version()),
            ExtKind::Aggregate => self.aggregate(name).map(|e| e.version()),
            ExtKind::Function => self.function(name).map(|e| e.version()),
        }
    }

    /// A reference to the registered extension, for `CoreProgram::requires`.
    pub(crate) fn reference(&self, kind: ExtKind, name: &str) -> Option<ExtRef> {
        Some(ExtRef {
            kind,
            name: name.into(),
            version: self.version(kind, name)?,
        })
    }

    /// The registry as data, for front ends (the Python SDK) to build against.
    pub(crate) fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "outputs": self.outputs.values().map(|e| serde_json::json!({
                "name": e.name(),
                "version": e.version(),
                "value_type": e.value_type(),
                "props": e.props(),
            })).collect::<Vec<_>>(),
            "aggregates": self.aggregates.values().map(|e| serde_json::json!({
                "name": e.name(),
                "version": e.version(),
                "linear": e.linear(),
            })).collect::<Vec<_>>(),
            "functions": self.functions.values().map(|e| serde_json::json!({
                "name": e.name(),
                "version": e.version(),
                "min_args": e.arity().start(),
                "max_args": e.arity().end(),
            })).collect::<Vec<_>>(),
        })
    }
}
