# sensys-sdk

SDKs for SenSys.

- `python/`: the `sensys` Python package. Write policies in Python, compile
  them to core IR, check them and evaluate decisions
  (`internal/docs/python-sdk.mdx`), and put an agent under a program by
  wrapping its chat-completions client, `s.wrap(client, compiled)`
  (`internal/docs/client-wrapper.mdx`).

Planned: a gateway, for agents that are not in Python.
