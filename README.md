# SenSys

> **This repo is still under development and is mostly concept work at this point!**
> Expect things to change or break.

**A control plane for AI agents.**

Every agent runs in an environment: a sandbox with tools, files, APIs and
people to talk to. Each action the agent takes changes the state of that
environment, and what comes back changes what is in the model's context.
Step after step, that is the agent's trajectory.

SenSys lets you write rules over the whole trajectory, not one step at a
time. Given everything that has happened so far, you control:

- **What the agent can do.** Which actions it may take in the environment. *No shell commands once it has read a web page.*
- **What the agent can observe.** Which parts of the environment's state may enter its context. *A file holding an API key stays in the sandbox and never reaches the model.*
- **What the agent can say.** What it may tell the user or another agent. *Once internal pricing is in its context, it can't talk about pricing.*

You write the rules in Python:

```python
import sensys as s

p = s.Program("support")
read  = p.tool("read_file", args={"path": s.String}, result={"text": s.String})
fetch = p.tool("web_fetch", args={"url": s.String}, result={"body": s.String})
shell = p.tool("run_shell", args={"cmd": s.String})

secret    = p.mark("secret", regex=r"sk-[A-Za-z0-9]{20,}")
untrusted = p.mark("untrusted", tools=[fetch])
pricing   = p.mark("internal_pricing", ask="Does this contain internal pricing?", min_score=0.9)

# what it does
p.policy("no_shell_after_web", on=shell, require=~s.session.has(untrusted),
         on_pass=s.ALLOW, on_fail=s.BLOCK)
# what it sees
p.policy("no_secret_files", on=read.result, require=~s.event.has(secret),
         on_pass=s.ALLOW, on_fail=s.BLOCK)
# what it says
p.policy("no_pricing_talk", on=p.messages().by("agent"), require=~s.context.has(pricing),
         on_pass=s.ALLOW, on_fail=s.BLOCK)
```

A mark is anything you want to track: a regex, the output of a tool, or a
question answered by a small decision model.

Putting an agent under the rules is one line around the client it already uses:

```python
client = s.wrap(OpenAI(), p.compile(), model=s.DecisionModel(...))
```

## How it works

Policies compile to a small IR. A Rust engine evaluates it exactly: the same
trajectory always gets the same decisions. No model runs inside the engine; a
model's judgment only enters as a recorded fact. Every block carries a
reason, which goes back to the agent so it can change course, and every
decision is written to a journal that can be replayed.

```text
sensys-engine/   Rust compiler, checker and runtime
sensys-runtime/  Rust runtime core (the guard)
sensys-sdk/      Python package
internal/docs/   Design docs
```

Licensed under Apache-2.0.
