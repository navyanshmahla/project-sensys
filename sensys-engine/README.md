# sensys-engine

Rust compiler for the SenSys policy language.

Implemented:

- `.sensys` lexer and parser (`src/frontend/`)
- semantic validation against tool, environment and agent schemas
- lowering to core IR, the canonical artifact (`src/core_ir/`), with an
  extension registry for outputs, aggregates and functions
- logical planning, rule-based optimization, incremental and physical planning
- a test-only physical-plan executor with model-based and scaling tests

Planned:

- the production runtime that admits events and decides proposals

CLI:

```bash
cargo run --bin sensys -- compile policy.sensys [--format json|cbor] [--out file]
cargo run --bin sensys -- plan policy.sensys [--stage physical|incremental]
cargo run --bin sensys -- hash compiled.sensysc
```
