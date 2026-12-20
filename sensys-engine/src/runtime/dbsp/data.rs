//! Values and events as DBSP data.
//!
//! DBSP stores rows with rkyv, which cannot archive our big rationals. So a
//! value crosses into DBSP as bytes in a canonical form: two values are
//! equal exactly when their bytes are equal. That makes the bytes usable as
//! index and group keys. Their byte order is not the value order; anything
//! that needs value order decodes first.
//!
//! Layout: a tag byte, then
//! - numbers: numerator and denominator, each a length-prefixed big-endian
//!   two's complement integer (`Exact` keeps them in lowest terms);
//! - timestamps and durations: one such integer;
//! - strings: length-prefixed UTF-8;
//! - arrays: a count, then the items;
//! - records: a count, then name and value pairs in name order.
//!
//! Lengths and counts are `u32`, big-endian.

use crate::core_ir::CoreEvent;
use crate::optimizer::reference::{Exact, Value};
use feldera_macros::{IsNone, OrdRepr};
use num_bigint::BigInt;
use rkyv::{Archive, Serialize};
use size_of::SizeOf;
use std::collections::BTreeMap;

const MISSING: u8 = 0;
const NULL: u8 = 1;
const FALSE: u8 = 2;
const TRUE: u8 = 3;
const NUMBER: u8 = 4;
const STRING: u8 = 5;
const TIMESTAMP: u8 = 6;
const DURATION: u8 = 7;
const ARRAY: u8 = 8;
const RECORD: u8 = 9;

/// The canonical bytes of a value.
pub(crate) fn encode(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write(value, &mut out);
    out
}

/// The canonical bytes of a tuple of values, as one key.
pub(crate) fn encode_key(values: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        write(value, &mut out);
    }
    out
}

fn length(n: usize, out: &mut Vec<u8>) {
    let n = u32::try_from(n).expect("a value larger than 4 GiB");
    out.extend_from_slice(&n.to_be_bytes());
}

fn bytes(data: &[u8], out: &mut Vec<u8>) {
    length(data.len(), out);
    out.extend_from_slice(data);
}

fn write(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Missing => out.push(MISSING),
        Value::Null => out.push(NULL),
        Value::Boolean(false) => out.push(FALSE),
        Value::Boolean(true) => out.push(TRUE),
        Value::Number(n) => {
            out.push(NUMBER);
            bytes(&n.numerator().to_signed_bytes_be(), out);
            bytes(&n.denominator().to_signed_bytes_be(), out);
        }
        Value::String(s) => {
            out.push(STRING);
            bytes(s.as_bytes(), out);
        }
        Value::Timestamp(t) => {
            out.push(TIMESTAMP);
            bytes(&t.to_signed_bytes_be(), out);
        }
        Value::Duration(d) => {
            out.push(DURATION);
            bytes(&d.to_signed_bytes_be(), out);
        }
        Value::Array(items) => {
            out.push(ARRAY);
            length(items.len(), out);
            items.iter().for_each(|item| write(item, out));
        }
        Value::Record(fields) => {
            out.push(RECORD);
            length(fields.len(), out);
            for (name, field) in fields {
                bytes(name.as_bytes(), out);
                write(field, out);
            }
        }
    }
}

/// The value `encode` wrote; `None` for anything else.
pub(crate) fn decode(mut data: &[u8]) -> Option<Value> {
    let value = read(&mut data)?;
    data.is_empty().then_some(value)
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = data.split_at_checked(n)?;
    *data = tail;
    Some(head)
}

fn read_length(data: &mut &[u8]) -> Option<usize> {
    Some(u32::from_be_bytes(take(data, 4)?.try_into().ok()?) as usize)
}

fn read_bytes<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = read_length(data)?;
    take(data, n)
}

fn read_integer(data: &mut &[u8]) -> Option<BigInt> {
    Some(BigInt::from_signed_bytes_be(read_bytes(data)?))
}

fn read_string(data: &mut &[u8]) -> Option<String> {
    String::from_utf8(read_bytes(data)?.to_vec()).ok()
}

fn read(data: &mut &[u8]) -> Option<Value> {
    Some(match take(data, 1)?[0] {
        MISSING => Value::Missing,
        NULL => Value::Null,
        FALSE => Value::Boolean(false),
        TRUE => Value::Boolean(true),
        NUMBER => {
            let numerator = read_integer(data)?;
            Value::Number(Exact::new(numerator, read_integer(data)?).ok()?)
        }
        STRING => Value::String(read_string(data)?),
        TIMESTAMP => Value::Timestamp(read_integer(data)?),
        DURATION => Value::Duration(read_integer(data)?),
        ARRAY => {
            let count = read_length(data)?;
            Value::Array((0..count).map(|_| read(data)).collect::<Option<_>>()?)
        }
        RECORD => {
            let count = read_length(data)?;
            let mut fields = BTreeMap::new();
            for _ in 0..count {
                fields.insert(read_string(data)?, read(data)?);
            }
            Value::Record(fields)
        }
        _ => return None,
    })
}

/// One log entry as a DBSP row. Ordering and equality are DBSP's own
/// (field by field); the engine's order is always computed from the decoded
/// event.
#[derive(
    Clone,
    Default,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    SizeOf,
    Archive,
    Serialize,
    rkyv::Deserialize,
    IsNone,
    OrdRepr,
)]
#[archive_attr(derive(Ord, Eq, PartialEq, PartialOrd))]
pub(crate) struct Stored {
    pub session: String,
    pub step: u64,
    /// Nanoseconds, as a big-endian two's complement integer of any size.
    pub time: Vec<u8>,
    pub id: String,
    /// `encode` of the event's value.
    pub value: Vec<u8>,
}

impl Stored {
    pub(crate) fn new(session: &str, event: &CoreEvent) -> Self {
        Self {
            session: session.into(),
            step: event.step,
            time: event.time.to_signed_bytes_be(),
            id: event.id.clone(),
            value: encode(&event.value),
        }
    }

    /// The event back, for the evaluator. `kind` is not stored: the
    /// relation a row sits in says what it is.
    pub(crate) fn event(&self, kind: &str) -> Option<CoreEvent> {
        Some(CoreEvent {
            kind: kind.into(),
            step: self.step,
            time: BigInt::from_signed_bytes_be(&self.time),
            id: self.id.clone(),
            value: decode(&self.value)?,
        })
    }
}

/// A log entry inside one relation (`compile::Relation`): the row a scan
/// reads, under the key the scan is looked up by.
#[derive(
    Clone,
    Default,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    SizeOf,
    Archive,
    Serialize,
    rkyv::Deserialize,
    IsNone,
    OrdRepr,
)]
#[archive_attr(derive(Ord, Eq, PartialEq, PartialOrd))]
pub(crate) struct Entry {
    pub relation: u32,
    /// False when the row has no usable key; such rows answer every lookup.
    pub keyed: bool,
    pub key: Vec<u8>,
    pub row: Stored,
}
