use super::data::{decode, encode, encode_key, Stored};
use crate::core_ir::CoreEvent;
use crate::optimizer::reference::{Exact, Value};
use dbsp::typed_batch::IndexedZSetReader;
use dbsp::utils::Tup2;
use dbsp::{OrdIndexedZSet, OutputHandle, RootCircuit, Runtime, ZSetHandle};
use num_bigint::BigInt;
use proptest::prelude::*;
use std::collections::BTreeMap;

fn big() -> impl Strategy<Value = BigInt> {
    prop_oneof![
        any::<i8>().prop_map(BigInt::from),
        any::<i128>().prop_map(BigInt::from),
        any::<i128>().prop_map(|n| BigInt::from(n) * BigInt::from(u64::MAX) * 255),
    ]
}

fn value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Missing),
        Just(Value::Null),
        any::<bool>().prop_map(Value::Boolean),
        (big(), big()).prop_filter_map("zero denominator", |(n, d)| Exact::new(n, d).ok().map(Value::Number)),
        "[a-c\u{e9}]{0,3}".prop_map(Value::String),
        big().prop_map(Value::Timestamp),
        big().prop_map(Value::Duration),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map("[a-c]{0,2}", inner, 0..4).prop_map(Value::Record),
        ]
    })
}

proptest! {
    #[test]
    fn values_round_trip(v in value()) {
        prop_assert_eq!(decode(&encode(&v)), Some(v));
    }

    /// Bytes are equal exactly when values are: bytes can be keys.
    #[test]
    fn bytes_are_canonical(a in value(), b in value()) {
        prop_assert_eq!(a == b, encode(&a) == encode(&b));
    }

    /// A key of several values never collides with a different tuple.
    #[test]
    fn keys_are_unambiguous(a in prop::collection::vec(value(), 0..3), b in prop::collection::vec(value(), 0..3)) {
        prop_assert_eq!(a == b, encode_key(&a) == encode_key(&b));
    }

    #[test]
    fn truncated_or_padded_bytes_do_not_decode(v in value(), cut in 0usize..64) {
        let bytes = encode(&v);
        if cut < bytes.len() {
            prop_assert_eq!(decode(&bytes[..cut]), None);
        }
        let mut padded = bytes;
        padded.push(0);
        prop_assert_eq!(decode(&padded), None);
    }
}

#[test]
fn equal_numbers_have_equal_bytes() {
    let half = |n: i32, d: i32| encode(&Value::Number(Exact::new(n, d).unwrap()));
    assert_eq!(half(1, 2), half(-2, -4));
    assert_ne!(half(1, 2), half(-1, 2));
    assert_ne!(encode(&Value::number(1)), encode(&Value::Timestamp(1.into())));
    assert_ne!(encode(&Value::String("1".into())), encode(&Value::number(1)));
}

fn event(step: u64, user: &str, amount: i64) -> CoreEvent {
    CoreEvent {
        kind: "tool_completed".into(),
        step,
        time: BigInt::from(step) * 1_000_000_000,
        id: format!("c{step}"),
        value: Value::record([("user", Value::String(user.into())), ("amount", Value::number(amount))]),
    }
}

#[test]
fn stored_events_round_trip_and_reject_huge_times() {
    let e = event(7, "u", 3);
    assert_eq!(Stored::new("s", &e).unwrap().event("tool_completed"), Some(e.clone()));
    let mut far = e;
    far.time = BigInt::from(i128::MAX) + 1;
    assert_eq!(Stored::new("s", &far), None);
}

type ByUser = OrdIndexedZSet<Tup2<String, Vec<u8>>, Stored>;

fn by_user(circuit: &mut RootCircuit) -> anyhow::Result<(ZSetHandle<Stored>, OutputHandle<ByUser>)> {
    let (rows, input) = circuit.add_input_zset::<Stored>();
    let indexed = rows.map_index(|row| {
        let user = match row.event("tool_completed").map(|e| e.value) {
            Some(Value::Record(mut fields)) => fields.remove("user").unwrap_or(Value::Missing),
            _ => Value::Missing,
        };
        (Tup2(row.session.clone(), encode_key(&[user])), row.clone())
    });
    Ok((input, indexed.output()))
}

/// Our row type works as DBSP data: it is indexed by a key computed from its
/// decoded value, deltas come out per transaction, and retraction removes.
#[test]
fn rows_flow_through_a_circuit() {
    let (mut circuit, (input, output)) = Runtime::init_circuit(1, by_user).unwrap();
    let mut view: BTreeMap<(String, Vec<u8>), Vec<u64>> = BTreeMap::new();
    let step = |circuit: &mut dbsp::DBSPHandle, view: &mut BTreeMap<(String, Vec<u8>), Vec<u64>>| {
        circuit.transaction().unwrap();
        for (Tup2(session, key), row, weight) in output.consolidate().iter() {
            let rows = view.entry((session, key)).or_default();
            if weight > 0 {
                rows.push(row.step);
            } else {
                rows.retain(|s| *s != row.step);
            }
        }
    };
    for (session, e) in [("a", event(1, "u1", 5)), ("a", event(2, "u2", 6)), ("b", event(1, "u1", 7)), ("a", event(3, "u1", 8))] {
        input.push(Stored::new(session, &e).unwrap(), 1);
        step(&mut circuit, &mut view);
    }
    let key = |session: &str, user: &str| (session.to_string(), encode_key(&[Value::String(user.into())]));
    assert_eq!(view[&key("a", "u1")], [1, 3]);
    assert_eq!(view[&key("a", "u2")], [2]);
    assert_eq!(view[&key("b", "u1")], [1]);
    input.push(Stored::new("a", &event(1, "u1", 5)).unwrap(), -1);
    step(&mut circuit, &mut view);
    assert_eq!(view[&key("a", "u1")], [3]);
    circuit.kill().unwrap();
}
