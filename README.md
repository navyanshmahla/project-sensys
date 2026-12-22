# SenSys

> **This repo is still under development and is mostly concept work at this point!**
> Expect things to change or break.

SenSys is a policy compiler and engine for AI agent tool calls. You write
policies in Python; SenSys decides whether a tool call, a tool result or a
message is allowed, and gives the reason.

```text
sensys-engine/   Rust compiler, checker and runtime
sensys-runtime/  Rust runtime core (the guard)
sensys-sdk/      Python package
internal/docs/   Design docs
```

Licensed under Apache-2.0.
