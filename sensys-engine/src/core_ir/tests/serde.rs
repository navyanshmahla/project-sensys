//! The core IR survives JSON.

use super::ext::program;
use super::parity::translated;
use crate::core_ir::{CoreProgram, Registry};
use crate::physical_plan::fixtures::FIXTURES;
use crate::{compile_sensys_source, LoweringContext};

fn round_trip(program: &CoreProgram) {
    let json = serde_json::to_string_pretty(program).unwrap();
    let back: CoreProgram = serde_json::from_str(&json).unwrap();
    assert_eq!(&back, program);
}

#[test]
fn programs_round_trip_through_json() {
    let registry = Registry::builtin();
    for (_, source) in FIXTURES {
        let ir = compile_sensys_source(
            source,
            LoweringContext {
                policy_bundle_id: "serde".into(),
                version: "1".into(),
                environment_id: "test".into(),
            },
        )
        .unwrap();
        round_trip(&translated(&ir, &registry));
    }
    round_trip(&program(&Registry::builtin()));
}
