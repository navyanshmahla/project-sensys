# SenSys Skill

Use this skill when working on SenSys, the policy compiler and engine for AI
agent tool-call enforcement.

## Context

SenSys has three major parts:

- `sensys-engine`: Rust compiler (frontend, PolicyIR, planner, optimizer,
  physical plans).
- `sensys-sdk`: framework adapters and pre-tool-call hooks.
- `sensys-llm`: natural-language policy to `.sensys` compiler assistant.

The formal policy language is APL, AI Agent Policy Language. Source files use
the `.sensys` extension and start with `SENSYS 1`.

## Canonical Docs

Read these first:

- `internal/docs/sensys-syntax.mdx`
- `internal/docs/policy-ir.mdx`
- `internal/docs/sensys-examples.mdx`

## Current Scope

SenSys only enforces precise tool-call policies.

Out of scope:

- Natural-language response semantics.
- Reasoning/thinking-token policies.
- Free-form code/tool semantic analysis.

## Core Model

A policy triggers on a proposed tool call (`WHEN tool.PROPOSED`), binds facts
from the run's tool-call history with SQL-like queries (`LET x = SELECT ...
FROM tool.COMPLETED AS r ... WITHIN 24h`), and checks them with `REQUIRE`
expressions. Each policy yields PASS, FAIL, MISSING or ERROR, mapped to ALLOW,
WARN, REQUIRE_HUMAN_APPROVAL or BLOCK; the most severe decision wins.

Every `.sensys` syntax primitive must lower directly into PolicyIR. The
planner turns PolicyIR into incremental physical plans; the production runtime
that executes them is not built yet.
