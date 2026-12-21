# SenSys Agent Instructions

This repository contains SenSys, a policy compiler and engine for AI agent
tool-call enforcement.

Formal naming:

- SenSys: system/runtime/engine.
- APL: AI Agent Policy Language.
- `.sensys`: source file extension. Files start with the header `SENSYS 1`.

Repository layout:

```text
sensys-engine/  Rust compiler, checker and runtime: frontend, core IR, check, runtime.
sensys-runtime/ Rust runtime core (`Guard`): builds events, tracks the context, calls the
                decision model, applies decisions. No server.
sensys-sdk/     SDKs: the Python package (sensys-sdk/python); framework adapters later.
sensys-llm/     NL policy to .sensys compiler assistant.
internal/       Internal Mintlify docs site and design specs (docs.json + docs/).
```

Before editing implementation, read:

```text
internal/docs/sensys-syntax.mdx
internal/docs/core-ir.mdx
internal/docs/sensys-examples.mdx
```

Design rules:

- SenSys decides tool calls, returned results and messages. No model runs
  inside the engine. A model's judgment reaches a policy only as a stored
  fact on an event (`judgments`); see `internal/docs/context-policies.mdx`.
  The decision model is called by the runtime core (`sensys-runtime/`,
  `internal/docs/runtime-core.mdx`), never by the engine.
- Core IR (`sensys-engine/src/core_ir/`, `internal/docs/core-ir.mdx`) is the
  canonical artifact. What a runtime backend builds from it is internal and
  is always rebuilt from core IR.
- Every `.sensys` syntax primitive must lower cleanly into core IR.
- New features are extensions, not changes to the fixed core: an output kind,
  aggregate or scalar function is one file in `src/core_ir/ext/` plus one
  line in `Registry::builtin`. Event kinds are data.
- The core IR reference evaluator (`src/core_ir/eval/`) defines policy
  semantics. Every runtime backend must agree with it.
- SenSys Engine should be implemented in Rust.
- Evaluation must be deterministic and literal: exact numbers, total ordering
  with stable tie-breakers, no dependence on storage order.
- The engine must not infer hidden ordering between dependencies.
- The runtime is `src/runtime/`. `runtime/reference.rs` is the specification;
  the DBSP backend (`runtime/dbsp/`, cargo feature `dbsp`) must decide the
  same. Run `cargo test` with and without `--features dbsp`.
- A backend may skip a row or answer from a running total only when the
  reference evaluator would have dropped the row, or computed that value,
  without a fault.
