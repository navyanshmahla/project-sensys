# SenSys Agent Instructions

This repository contains SenSys, a policy compiler and engine for AI agent
tool-call enforcement.

Formal naming:

- SenSys: system/runtime/engine.
- APL: AI Agent Policy Language.
- `.sensys`: source file extension. Files start with the header `SENSYS 1`.

Repository layout:

```text
sensys-engine/  Rust compiler: frontend, PolicyIR, planner, optimizer, physical plans.
sensys-sdk/     SDKs/adapters for agent frameworks.
sensys-llm/     NL policy to .sensys compiler assistant.
internal/       Internal Mintlify docs site and design specs (docs.json + docs/).
```

Before editing implementation, read:

```text
internal/docs/sensys-syntax.mdx
internal/docs/policy-ir.mdx
internal/docs/sensys-examples.mdx
```

Design rules:

- SenSys enforces tool-call policies only. Do not add NL semantic policy
  enforcement.
- PolicyIR (`sensys-engine/src/policy_ir.rs`, `internal/docs/policy-ir.mdx`) is
  the canonical artifact. Logical, incremental and physical plans are internal
  and are always rebuilt from PolicyIR.
- Every `.sensys` syntax primitive must lower cleanly into PolicyIR.
- The reference evaluator (`src/optimizer/reference/`) defines policy
  semantics. Optimizer rewrites and executors must agree with it.
- SenSys Engine should be implemented in Rust.
- Evaluation must be deterministic and literal: exact numbers, total ordering
  with stable tie-breakers, no dependence on storage order.
- The engine must not infer hidden ordering between dependencies.
- The production runtime is not built yet. `physical_plan/test_executor` is
  test-only and is the specification for it.
