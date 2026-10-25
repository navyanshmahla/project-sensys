# SenSys Skill

Use this skill when working on SenSys, the policy engine and kernel for AI agent
tool-call enforcement.

## Context

SenSys has three major parts:

- `sensys-engine`: Rust engine/parser/evaluator.
- `sensys-sdk`: framework adapters and pre-tool-call hooks.
- `sensys-llm`: natural-language policy to `.sensys` compiler assistant.

The formal policy language is APL, AI Agent Policy Language. Source files use
the `.sensys` extension.

## Canonical Docs

Read these first:

- `internal/docs/ir-v1.mdx`
- `internal/docs/sensys-syntax-v1.mdx`
- `internal/docs/sensys-examples-v1.mdx`

## Current Scope

V1 only enforces precise tool-call policies.

Out of scope for V1:

- Natural-language response semantics.
- Reasoning/thinking-token policies.
- Free-form code/tool semantic analysis.

## Core Model

SenSys evaluates a proposed ToolCallIR against prior ToolCallIR records in an
EventIR trace.

PolicyIR requirements use:

```text
quantifier + scope + optional agent_ids + pattern + predicates
```

Every `.sensys` syntax primitive must lower directly into PolicyIR.

