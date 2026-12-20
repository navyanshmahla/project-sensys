//! `count`, `sum`, `min`, `max`, with the reference semantics in
//! `optimizer/reference/value.rs`: exact sums, MISSING min/max of nothing,
//! ERROR on a non-number or a missing value.

use crate::core_ir::error;
use crate::core_ir::ext::AggregateFn;
use crate::core_ir::ir::TypeIr;
use crate::logical_plan::ir::AggregateIr;
use crate::optimizer::reference::value::aggregate;
use crate::optimizer::reference::{EvalResult, Exact, Value};

pub(crate) struct Count;
pub(crate) struct Sum;
pub(crate) struct Min;
pub(crate) struct Max;

fn numeric(function: AggregateIr, values: Option<Vec<Value>>, rows: usize) -> EvalResult<Value> {
    let values = values.ok_or_else(|| error("aggregate argument required"))?;
    aggregate(function, values, rows)
}

/// `min`/`max` of no rows is MISSING.
fn maybe_number() -> TypeIr {
    TypeIr::Optional {
        inner: Box::new(TypeIr::Number),
    }
}

impl AggregateFn for Count {
    fn result_type(&self, _: Option<&TypeIr>) -> TypeIr {
        TypeIr::Number
    }
    fn name(&self) -> &'static str {
        "count"
    }
    /// Counts rows; an argument is evaluated (it may fault) but not counted.
    fn eval(&self, _: Option<Vec<Value>>, rows: usize) -> EvalResult<Value> {
        Ok(Value::number(rows))
    }
    fn linear(&self) -> bool {
        true
    }
    /// Only without an argument: an argument can fault.
    fn given_totals(&self, rows: usize, sum: Option<&Exact>) -> Option<Value> {
        sum.is_none().then(|| Value::number(rows))
    }
}

impl AggregateFn for Sum {
    fn result_type(&self, _: Option<&TypeIr>) -> TypeIr {
        TypeIr::Number
    }
    fn name(&self) -> &'static str {
        "sum"
    }
    fn eval(&self, values: Option<Vec<Value>>, rows: usize) -> EvalResult<Value> {
        numeric(AggregateIr::Sum, values, rows)
    }
    fn linear(&self) -> bool {
        true
    }
    fn given_totals(&self, _: usize, sum: Option<&Exact>) -> Option<Value> {
        sum.map(|sum| Value::Number(sum.clone()))
    }
}

impl AggregateFn for Min {
    fn result_type(&self, _: Option<&TypeIr>) -> TypeIr {
        maybe_number()
    }
    fn name(&self) -> &'static str {
        "min"
    }
    fn eval(&self, values: Option<Vec<Value>>, rows: usize) -> EvalResult<Value> {
        numeric(AggregateIr::Min, values, rows)
    }
}

impl AggregateFn for Max {
    fn result_type(&self, _: Option<&TypeIr>) -> TypeIr {
        maybe_number()
    }
    fn name(&self) -> &'static str {
        "max"
    }
    fn eval(&self, values: Option<Vec<Value>>, rows: usize) -> EvalResult<Value> {
        numeric(AggregateIr::Max, values, rows)
    }
}
