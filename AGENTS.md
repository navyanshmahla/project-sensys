# SenSys Agent Instructions

This repository contains SenSys, a policy engine and kernel for AI agent
tool-call enforcement.

Formal naming:

- SenSys: system/runtime/kernel.
- APL: AI Agent Policy Language.
- `.sensys`: source file extension.

Repository layout:

```text
sensys-engine/  Rust engine, parser, IR, evaluator, runtime indexes.
sensys-sdk/     SDKs/adapters for agent frameworks.
sensys-llm/     NL policy to .sensys compiler assistant.
internal/       Internal Mintlify docs site and design specs (docs.json + docs/).
```

Before editing implementation, read:

```text
internal/docs/ir-v1.mdx
internal/docs/sensys-syntax-v1.mdx
internal/docs/sensys-examples-v1.mdx
```

Design rules:

- V1 is tool-call-only.
- Do not add NL semantic policy enforcement to V1.
- ToolCallIR, EventIR, and PolicyIR in `internal/docs/ir-v1.mdx` are canonical.
- Every `.sensys` syntax primitive must lower cleanly into PolicyIR.
- SenSys Engine should be implemented in Rust.
- The verifier should be deterministic and literal.
- The engine must not infer hidden ordering between dependencies.

