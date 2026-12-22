# sensys-engine

Rust compiler for the SenSys policy language.

Implemented:

- `.sensys` lexer and parser (`src/frontend/`)
- semantic validation against tool, environment and agent schemas
- lowering to core IR, the canonical artifact (`src/core_ir/`), with an
  extension registry for outputs, aggregates and functions
- a contradiction checker (`src/check/`)
- the runtime (`src/runtime/`): sessions, batch replay of traces, and two
  backends that decide the same: a reference one, and an incremental one on
  DBSP with checkpoints (cargo feature `dbsp`)

Planned:

- the gateway that puts the runtime in front of an agent's tool calls

CLI:

```bash
cargo run --bin sensys -- compile policy.sensys [--format json|cbor] [--out file]
cargo run --bin sensys -- check policy.sensys
cargo run --bin sensys -- eval policy.sensys trace.jsonl [--backend reference|dbsp]
cargo run --bin sensys -- explain-plan policy.sensys
cargo run --bin sensys -- hash compiled.sensysc
```
