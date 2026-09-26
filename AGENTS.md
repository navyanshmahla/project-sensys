# Mael Agent Instructions

This repository contains Mael, a policy engine and kernel for AI agent
tool-call enforcement.

Formal naming:

- Mael: system/runtime/kernel.
- APL: AI Agent Policy Language.
- `.mael`: source file extension.

Repository layout:

```text
mael-engine/  Rust engine, parser, IR, evaluator, runtime indexes.
mael-sdk/     SDKs/adapters for agent frameworks.
mael-llm/     NL policy to .mael compiler assistant.
docs/         Mintlify docs and internal design specs.
```

Before editing implementation, read:

```text
docs/ir-v1.mdx
docs/mael-syntax-v1.mdx
docs/mael-examples-v1.mdx
```

Design rules:

- V1 is tool-call-only.
- Do not add NL semantic policy enforcement to V1.
- ToolCallIR, EventIR, and PolicyIR in `docs/ir-v1.mdx` are canonical.
- Every `.mael` syntax primitive must lower cleanly into PolicyIR.
- Mael Engine should be implemented in Rust.
- The verifier should be deterministic and literal.
- The engine must not infer hidden ordering between dependencies.

