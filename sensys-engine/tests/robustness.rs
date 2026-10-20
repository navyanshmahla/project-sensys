mod common;

use common::{ctx, refund_source};
use sensys_engine::{compile_sensys_source, parse_sensys, sha256_hex, to_canonical_cbor};
use std::panic;

#[test]
fn parser_returns_results_without_panicking_on_invalid_inputs() {
    let inputs = [
        "",
        "\0",
        "policy",
        "tool t { args { x: array<> } result {} }",
        "tool t { args { x: madeup } result {} }",
        "policy p { when t proposed require exists before event.step { match t completed where } on pass allow on fail block }",
        "policy p { when t proposed require count before event.step < [] { match t completed } on pass allow on fail block }",
        "env { x: object { y: array<object { z: number }> }",
    ];

    for input in inputs {
        let result = panic::catch_unwind(|| parse_sensys(input));
        assert!(result.is_ok(), "parser panicked for input: {input:?}");
    }
}

#[test]
fn compiler_returns_results_without_panicking_on_invalid_inputs() {
    let inputs = [
        "tool t { args {} result {} } policy p { when missing proposed on pass allow on fail block }",
        "tool t { args { amount: number } result {} } policy p { when t proposed require exists before event.step { match t completed where event.args.amount > \"500\" } on pass allow on fail block }",
        "tool t { args {} result {} } agents { a } policy p { when t proposed require exists before event.step { agents [\"b\"] match t completed } on pass allow on fail block }",
    ];

    for input in inputs {
        let result = panic::catch_unwind(|| compile_sensys_source(input, ctx()));
        assert!(result.is_ok(), "compiler panicked for input: {input:?}");
    }
}

#[test]
fn canonical_cbor_is_deterministic_across_repeated_serializations() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let first = to_canonical_cbor(&compiled).unwrap();

    for _ in 0..10 {
        let next = to_canonical_cbor(&compiled).unwrap();
        assert_eq!(next, first);
        assert_eq!(sha256_hex(&next), sha256_hex(&first));
    }
}
