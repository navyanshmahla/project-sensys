//! The core IR survives JSON.

use super::ext::program;
use super::parity::compile;
use crate::core_ir::{CoreProgram, Registry};
use crate::physical_plan::fixtures::FIXTURES;

fn round_trip(program: &CoreProgram) {
    let json = serde_json::to_string_pretty(program).unwrap();
    let back: CoreProgram = serde_json::from_str(&json).unwrap();
    assert_eq!(&back, program);
}

#[test]
fn programs_round_trip_through_json() {
    for (_, source) in FIXTURES {
        round_trip(&compile(source));
    }
    round_trip(&program(&Registry::builtin()));
}
