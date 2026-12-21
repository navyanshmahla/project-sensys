"""A chat-completions conversation under a guard.

`ChatSession` is the part of the client wrapper (`sensys.wrap`) that knows
the message format and nothing about any client. For each model request:

    request = chat.outgoing(messages)      # what to send to the model
    while True:
        reply = ...call the model with chat.request...
        final = chat.incoming(reply)       # the reply's `message`, as a dict
        if final is not None:
            break                          # give `final` to the caller
        # else: chat.request grew; ask the model again

`outgoing` tells the guard about every message it has not seen (tool
results, user and system messages) and returns the list with whatever the
model must not see replaced by the reason. `incoming` decides the reply:
its text as a message from the agent, each tool call as a call. A refused
call is taken out of the reply and put back, with the reason as its
result, in every later request, so the caller never runs it and the model
knows what happened.

`aoutgoing` and `aincoming` are the same for an async caller.
"""

from __future__ import annotations

import json

from ._native import SensysError
from .guard import GuardSession, Verdict

REFUSAL = "I can't help with that."

_CALL = "This tool call was not run. {reason}"
_RESULT = "The result of this tool call was withheld. {reason}"
_NO_CALL = "This result was withheld: no allowed tool call is waiting for it."
_MESSAGE = "[A {role} message was withheld. {reason}]"
_REPLY = "Your last reply was not delivered. {reason} Reply again without what was refused."

# The sender a policy sees (`p.messages().by(...)`) for each chat role.
_SENDERS = {"user": "user", "system": "system", "developer": "system", "assistant": "agent"}


def _drive(coroutine):
    """Run a coroutine that never waits (the sync guard methods do not)."""
    try:
        coroutine.send(None)
    except StopIteration as done:
        return done.value
    coroutine.close()
    raise RuntimeError("a sync chat session waited on something")


def plain(value):
    """A message, or part of one, as plain dicts and lists. A client's own
    message objects (anything with `model_dump`) are accepted."""
    if hasattr(value, "model_dump"):
        return value.model_dump(exclude_none=True)
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    if hasattr(value, "__dict__") and not isinstance(value, type):
        return {k: plain(v) for k, v in vars(value).items() if not k.startswith("_")}
    return value


def text_of(content) -> str:
    """The text of a message's content: a string, or the text parts of a
    list of parts joined. Other parts (images, audio) are not text."""
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    parts = []
    for part in content:
        if isinstance(part, str):
            parts.append(part)
        elif isinstance(part, dict) and part.get("type") in ("text", "input_text", "output_text", None):
            parts.append(str(part.get("text", "")))
    return "\n".join(parts)


def _call_parts(call: dict):
    """A tool call's provider id, tool name and arguments (None when they
    are not a JSON object)."""
    body = call.get("function") or call.get("custom") or {}
    raw = body.get("arguments", body.get("input"))
    if "custom" in call and "function" not in call:
        args = {"input": raw}
    else:
        try:
            args = json.loads(raw) if isinstance(raw, str) and raw.strip() else ({} if raw in (None, "") else raw)
        except ValueError:
            args = None
        if not isinstance(args, dict):
            args = None
    return call.get("id"), str(body.get("name", "")), args


def _key(message: dict) -> str:
    """What makes a message the same message when it comes back in a later
    request. An assistant message is known by its text and its calls' ids
    and tools, not their arguments: callers often rebuild those."""
    role = message.get("role")
    if role == "assistant":
        calls = [[c.get("id"), _call_parts(c)[1]] for c in message.get("tool_calls") or []]
        return json.dumps([role, text_of(message.get("content")), calls])
    content = message.get("content")
    return json.dumps([role, content, message.get("tool_call_id"), message.get("name")], sort_keys=True, default=str)


def _refused(reason: str) -> Verdict:
    """A refusal the wrapper makes itself, for what cannot reach the guard."""
    return Verdict(decision="block", allowed=False, held=False, reason=reason, decided=False)


class ChatSession:
    """One conversation (one agent instance) in the chat-completions
    format, on one `GuardSession`."""

    def __init__(
        self, run: GuardSession, compiled, *, retries: int = 2, refusal: str = REFUSAL,
        agent_id: str | None = None, on_verdict=None, asynchronous: bool = False,
    ):
        self.run, self.retries, self.refusal = run, retries, refusal
        self.agent_id, self.on_verdict, self.asynchronous = agent_id, on_verdict, asynchronous
        kinds = {kind["name"]: kind for kind in compiled.ir["event_kinds"]}
        self._has_messages = "message" in kinds
        # Per tool, the fields its result declares: [(name, type)].
        self._results = {}
        for variant in kinds.get("tool_completed", {}).get("variants", []):
            result = next((f for f in variant["fields"] if f["name"] == "result"), None)
            fields = result["type"].get("fields", []) if result else []
            self._results[variant["key"]] = [(f["name"], f["type"].get("type")) for f in fields]
        self._seen: dict[str, list] = {}  # message key -> one entry per time it occurred
        self._waiting: dict[str, tuple] = {}  # provider call id -> (guard call id, tool)
        self._used: dict[str, int] = {}  # provider call id -> times proposed
        self.request: list = []  # the messages to send to the model now
        self.verdicts: list = []  # every verdict of the current request
        self._before: list = []  # turns the caller never saw, to put back later
        self._tries = 0

    # -- the two halves, sync and async ---------------------------------

    def outgoing(self, messages) -> list:
        return _drive(self._outgoing(messages))

    def incoming(self, reply):
        return _drive(self._incoming(reply))

    async def aoutgoing(self, messages) -> list:
        return await self._outgoing(messages)

    async def aincoming(self, reply):
        return await self._incoming(reply)

    # -- the guard ------------------------------------------------------

    async def _decide(self, method: str, *args, **kwargs) -> Verdict:
        kwargs["agent_id"] = self.agent_id
        if self.asynchronous:
            verdict = await getattr(self.run, "a" + method)(*args, **kwargs)
        else:
            verdict = getattr(self.run, method)(*args, **kwargs)
        return self._note(verdict)

    def _note(self, verdict: Verdict) -> Verdict:
        self.verdicts.append(verdict)
        if self.on_verdict is not None:
            self.on_verdict(verdict)
        return verdict

    def _guard_id(self, provider_id: str) -> str:
        """The engine refuses an id it has seen; some servers reuse them."""
        count = self._used.get(provider_id, 0) + 1
        self._used[provider_id] = count
        return provider_id if count == 1 else f"{provider_id}~{count}"

    async def _propose(self, call: dict) -> Verdict:
        """Decide one tool call; an allowed one waits for its result."""
        provider_id, tool, args = _call_parts(call)
        if args is None:
            return self._note(_refused(f"BLOCK: the arguments of `{tool}` are not a JSON object."))
        guard_id = self._guard_id(provider_id)
        verdict = await self._decide("call", tool, args, id=guard_id)
        if verdict.allowed:
            self._waiting[provider_id] = (guard_id, tool)
        return verdict

    def _result(self, tool: str, content):
        """A tool message's content as the result the tool declares, or
        None when it cannot be."""
        fields = self._results.get(tool, [])
        if not fields:
            return {}
        text = text_of(content)
        try:
            parsed = json.loads(text)
        except ValueError:
            parsed = None
        names = [name for name, _ in fields]
        if isinstance(parsed, dict) and parsed and all(key in names for key in parsed):
            return parsed
        if len(fields) == 1 and fields[0][1] in ("string", "any"):
            return {names[0]: text}
        return parsed if isinstance(parsed, dict) else None

    # -- what goes to the model -----------------------------------------

    async def _outgoing(self, messages) -> list:
        self.verdicts, self._before, self._tries = [], [], 0
        counts: dict[str, int] = {}
        request = []
        for original in messages:
            message = plain(original)
            if message.get("role") == "function" or message.get("function_call"):
                raise SensysError("the legacy `function_call` format is not guarded: use `tools`")
            key = _key(message)
            nth = counts.get(key, 0)
            counts[key] = nth + 1
            entries = self._seen.setdefault(key, [])
            if nth == len(entries):
                entries.append(await self._ingest(message))
            entry = entries[nth]
            request.extend(entry.get("before", []))
            if "replace" in entry:
                request.append({**message, "content": entry["replace"]})
            elif entry.get("refused"):
                request.append({**message, "tool_calls": entry["calls"]})
                request.extend(_results(entry["calls"], entry["refused"]))
            else:
                request.append(original)
        self.request = request
        return request

    async def _ingest(self, message: dict) -> dict:
        """Tell the guard about a message it has not seen. Returns how to
        send it to the model, now and in every later request."""
        role = message.get("role")
        if role == "tool":
            waiting = self._waiting.pop(message.get("tool_call_id"), None)
            if waiting is None:
                return {"replace": _NO_CALL}
            guard_id, tool = waiting
            result = self._result(tool, message.get("content"))
            if result is None:
                verdict = self._note(_refused(f"BLOCK: the result of `{tool}` is not the JSON object it declares."))
            else:
                verdict = await self._decide("result", guard_id, result)
            return {} if verdict.allowed else {"replace": _RESULT.format(reason=verdict.reason)}
        if role == "assistant":
            # From before the wrapper: it happened, so it is only recorded.
            if self._has_messages and text_of(message.get("content")):
                await self._decide("message", "agent", text_of(message.get("content")))
            for call in message.get("tool_calls") or []:
                await self._propose(call)
            return {}
        text = text_of(message.get("content"))
        if not self._has_messages or not text or role not in _SENDERS:
            return {}
        verdict = await self._decide("message", _SENDERS[role], text)
        return {} if verdict.allowed else {"replace": _MESSAGE.format(role=role, reason=verdict.reason)}

    # -- what comes back ------------------------------------------------

    async def _incoming(self, reply):
        """Decide the model's reply. Returns the message for the caller,
        or None after adding to `request` what the model is asked again
        with."""
        reply = plain(reply)
        if reply.get("function_call"):
            raise SensysError("the legacy `function_call` format is not guarded: use `tools`")
        calls = [{**call, "id": call.get("id") or f"call_{n}"} for n, call in enumerate(reply.get("tool_calls") or [], 1)]
        text = text_of(reply.get("content"))

        content = reply.get("content")
        if text and self._has_messages:
            verdict = await self._decide("message", "agent", text)
            if not verdict.allowed:
                if not calls:
                    if self._tries >= self.retries:
                        return self._final({"role": "assistant", "content": self.refusal}, [], {})
                    self._tries += 1
                    self.request = self.request + [
                        {"role": "assistant", "content": text},
                        {"role": "user", "content": _REPLY.format(reason=verdict.reason)},
                    ]
                    return None
                content = None  # the turn goes on with its calls, without the text

        kept, refused = [], {}
        for call in calls:
            verdict = await self._propose(call)
            if verdict.allowed:
                kept.append(call)
            else:
                refused[call["id"]] = _CALL.format(reason=verdict.reason)

        if calls and not kept and not text_of(content):
            # Nothing is left to give the caller: tell the model, ask again.
            hidden = [{"role": "assistant", "content": None, "tool_calls": calls}, *_results(calls, refused)]
            self._before = self._before + hidden
            if self._tries >= self.retries:
                return self._final({"role": "assistant", "content": self.refusal}, [], {})
            self._tries += 1
            self.request = self.request + hidden
            return None

        final = {**reply, "content": content}
        final.pop("tool_calls", None)
        if kept:
            final["tool_calls"] = kept
        return self._final(final, calls, refused)

    def _final(self, message: dict, calls: list, refused: dict) -> dict:
        """Remember a reply as given to the caller, with what was hidden
        from them, for when it comes back in a later request."""
        entry = {"before": self._before, "calls": calls, "refused": refused}
        self._seen.setdefault(_key(message), []).append(entry)
        self._before = []
        return message

    @property
    def context(self) -> list:
        return self.run.context


def _results(calls: list, refused: dict) -> list:
    """The tool messages that answer the refused calls."""
    return [
        {"role": "tool", "tool_call_id": call["id"], "content": refused[call["id"]]}
        for call in calls
        if call["id"] in refused
    ]
