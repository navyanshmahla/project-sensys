# sensys-runtime

The SenSys runtime core. `Guard` sits on top of `sensys-engine` and does what
the engine expects of its caller: it numbers steps, remembers calls until
their results, tracks what is in the model's context, asks the decision model
the program's questions, and applies each decision (a refused result is kept
as withheld, a refused message is dropped).

It is a library: no server and no provider wire format. A proxy, gateway or
SDK tells it what happened (`call`, `result`, `message`) and acts on the
`Verdict`.

```bash
cargo test                    # reference backend
cargo test --features dbsp    # also the incremental backend and stores
```

Docs: `internal/docs/runtime-core.mdx`.
