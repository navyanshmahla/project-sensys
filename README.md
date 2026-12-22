# SenSys

> **This repo is still under development and is mostly concept work at this point!**
> Expect things to change or break.

**Guardrails that know what your agent has seen.**

An agent changes the moment something lands in its context. Before it reads
a web page, `run_shell` is a tool. After, it is a way for a stranger's text
to run commands on your machine. Before it opens the pricing sheet,
`send_email` is harmless. After, it is a leak.

Guardrails that check one tool call at a time can't tell those apart. The
call looks the same; what changed is what the agent knows.

SenSys tracks what has entered the agent's context and lets you write rules
on it. Not a longer system prompt asking the model to behave: the rules are
enforced outside the model, on three things.

- **What the agent does.** No shell commands once it has read a web page.
- **What the agent gets to see.** A file with an API key in it never reaches the model.
- **What the agent says.** Once internal pricing is in its context, it can't talk about pricing.

Why it is worth a look:

- **One line to adopt.** Wrap the model client you already use. No gateway, no rewrite of your agent.
- **Same events, same decision.** Rules are evaluated exactly by a Rust engine, not guessed by another LLM.
- **The agent is told why.** Every block carries a reason that goes back to the model, so it changes course instead of getting stuck.
- **You can prove what happened.** Every decision lands in a hash-chained journal and can be replayed.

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
events always give the same decision. No model runs inside the engine; a
model's judgment only enters as a recorded fact, so every decision can be
replayed from the journal.

```text
sensys-engine/   Rust compiler, checker and runtime
sensys-runtime/  Rust runtime core (the guard)
sensys-sdk/      Python package
internal/docs/   Design docs
```

Licensed under Apache-2.0.
