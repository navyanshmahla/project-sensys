# Mael Skill

Use this skill when working on Mael, the policy engine and kernel for AI agent
tool-call enforcement.

## Context

Mael has three major parts:

- `mael-engine`: Rust engine/parser/evaluator.
- `mael-sdk`: framework adapters and pre-tool-call hooks.
- `mael-llm`: natural-language policy to `.mael` compiler assistant.

The formal policy language is APL, AI Agent Policy Language. Source files use
the `.mael` extension.

## Canonical Docs

Read these first:

- `docs/ir-v1.mdx`
- `docs/mael-syntax-v1.mdx`
- `docs/mael-examples-v1.mdx`

## Current Scope

V1 only enforces precise tool-call policies.

Out of scope for V1:

- Natural-language response semantics.
- Reasoning/thinking-token policies.
- Free-form code/tool semantic analysis.

## Core Model

Mael evaluates a proposed ToolCallIR against prior ToolCallIR records in an
EventIR trace.

PolicyIR requirements use:

```text
quantifier + scope + optional agent_ids + pattern + predicates
```

Every `.mael` syntax primitive must lower directly into PolicyIR.

