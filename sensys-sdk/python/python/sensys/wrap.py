"""Put an agent under a program by wrapping its model client.

    client = s.wrap(OpenAI(), compiled, model=s.DecisionModel(...))
    # the agent's code goes on using `client` as before

It works with any client that speaks the chat-completions format
(`client.chat.completions.create`), sync or async, whatever server is
behind it. `s.wrap_create(fn, compiled)` does the same for a bare function
such as `litellm.completion`.

One wrapped client is one session: one instance of an agent. On every
`create` the wrapper (see `sensys.chat`):

- tells the guard about the new messages in `messages`. A tool result or
  message the model must not see is replaced, in what is sent, by the
  reason;
- decides the model's reply. A refused tool call is taken out of the reply
  the caller gets, and the model is told why on the next request. Refused
  text makes the wrapper ask the model again, then return a fixed refusal.

`client.sensys` is the session: `verdicts` (of the last call), `context`,
`guard`, `new_session()`.
"""

from __future__ import annotations

import inspect
import types
import uuid

from ._native import SensysError
from .chat import REFUSAL, ChatSession

# Ways to call a model that the wrapper does not guard. They raise instead
# of passing through unchecked.
_UNGUARDED = {"responses", "completions", "beta", "realtime", "live", "with_raw_response", "with_streaming_response"}
_UNGUARDED_CHAT = {"parse", "stream", "with_raw_response", "with_streaming_response"}


def _dump(value):
    """A reply as plain dicts and lists, nothing left out."""
    if isinstance(value, dict):
        return {k: _dump(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_dump(v) for v in value]
    if hasattr(value, "model_dump"):
        return value.model_dump()
    if hasattr(value, "__dict__"):
        return {k: _dump(v) for k, v in vars(value).items() if not k.startswith("_")}
    return value


def _namespace(value):
    if isinstance(value, dict):
        return types.SimpleNamespace(**{k: _namespace(v) for k, v in value.items()})
    if isinstance(value, list):
        return [_namespace(v) for v in value]
    return value


def _build(like, data: dict, chunk: bool = False):
    """`data` as the kind of object the client returned `like` as: a dict
    for a dict, the client's own type when it can be rebuilt, else plain
    attribute objects."""
    if isinstance(like, dict):
        return data
    kind = type(like)
    if chunk:
        kind = None
        if type(like).__module__.split(".")[0] == "openai":
            from openai.types.chat import ChatCompletionChunk as kind
    if kind is not None and hasattr(kind, "model_validate"):
        return kind.model_validate(data)
    return _namespace(data)


def _add(total, usage):
    """Token counts summed over every request one `create` made."""
    if total is None or usage is None:
        return usage if total is None else total
    out = dict(total)
    for key, value in usage.items():
        if isinstance(value, dict):
            out[key] = _add(out.get(key), value)
        elif isinstance(value, (int, float)) and not isinstance(value, bool):
            out[key] = (out.get(key) or 0) + value
        elif key not in out:
            out[key] = value
    return out


def _checked(data: dict, final: dict, usage, as_object: bool) -> dict:
    """The model's last response with the checked message in it."""
    choice = data["choices"][0]
    original = choice.get("message") or {}
    if as_object and "tool_calls" in original and "tool_calls" not in final:
        final = {**final, "tool_calls": None}  # an object keeps the attribute
    reason = choice.get("finish_reason")
    if final.get("tool_calls"):
        reason = "tool_calls"
    elif reason in ("tool_calls", "function_call") or final.get("content") != original.get("content"):
        reason = "stop"
    choice = {**choice, "message": final, "finish_reason": reason}
    out = {**data, "choices": [choice]}
    if usage is not None:
        out["usage"] = usage
    return out


def _chunks(data: dict, include_usage: bool) -> list:
    """A checked response as the chunks a stream of it would carry."""
    base = {k: data.get(k) for k in ("id", "created", "model", "system_fingerprint", "service_tier") if k in data}
    base["object"] = "chat.completion.chunk"
    choice = data["choices"][0]
    message = choice["message"]

    def chunk(delta, finish=None):
        piece = {**base, "choices": [{"index": 0, "delta": delta, "finish_reason": finish, "logprobs": None}]}
        if include_usage:
            piece["usage"] = None
        return piece

    out = [chunk({"role": "assistant", "content": ""})]
    if message.get("content"):
        out.append(chunk({"content": message["content"]}))
    if message.get("refusal"):
        out.append(chunk({"refusal": message["refusal"]}))
    for index, call in enumerate(message.get("tool_calls") or []):
        out.append(chunk({"tool_calls": [{**call, "index": index}]}))
    out.append(chunk({}, choice.get("finish_reason")))
    if include_usage:
        out.append({**base, "choices": [], "usage": data.get("usage")})
    return out


class Stream:
    """A checked reply, replayed as a stream. The reply was read whole and
    decided before the first chunk: nothing unchecked is ever streamed."""

    def __init__(self, chunks: list):
        self._chunks = iter(chunks)

    def __iter__(self):
        return self

    def __next__(self):
        return next(self._chunks)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    def close(self):
        self._chunks = iter(())


class AsyncStream:
    """`Stream` for an async client."""

    def __init__(self, chunks: list):
        self._chunks = iter(chunks)

    def __aiter__(self):
        return self

    async def __anext__(self):
        try:
            return next(self._chunks)
        except StopIteration:
            raise StopAsyncIteration from None

    async def __aenter__(self):
        return self

    async def __aexit__(self, *exc):
        await self.close()

    async def close(self):
        self._chunks = iter(())

    aclose = close


class Sensys:
    """The session behind a wrapped client (`client.sensys`)."""

    def __init__(self, compiled, guard, session, asynchronous: bool, options: dict):
        self.compiled, self.guard, self.asynchronous, self._options = compiled, guard, asynchronous, options
        self.new_session(session)

    def new_session(self, id: str | None = None) -> None:
        """Start over as a new agent instance: an empty history and
        context, on the same guard."""
        self.session = self.guard.session(id or uuid.uuid4().hex)
        self.chat = ChatSession(self.session, self.compiled, asynchronous=self.asynchronous, **self._options)

    @property
    def verdicts(self) -> list:
        """Every verdict of the last `create`, in order."""
        return self.chat.verdicts

    @property
    def context(self) -> list:
        return self.session.context

    # -- one guarded request --------------------------------------------

    def _begin(self, args, kwargs):
        if args or "messages" not in kwargs:
            raise TypeError("a guarded create takes keyword arguments, with `messages`")
        if kwargs.get("n") not in (None, 1):
            raise SensysError("a guarded create returns one choice: `n` must be 1")
        kwargs = dict(kwargs)
        stream = bool(kwargs.pop("stream", False))
        options = kwargs.pop("stream_options", None) or {}
        return kwargs.pop("messages"), kwargs, stream, bool(_dump(options).get("include_usage"))

    @staticmethod
    def _message(data: dict) -> dict:
        choices = data.get("choices") or []
        if len(choices) != 1 or not isinstance(choices[0].get("message"), dict):
            raise SensysError("a guarded create needs a reply with one choice and a message")
        return choices[0]["message"]

    def _end(self, response, data, final, usage, stream, include_usage):
        data = _checked(data, final, usage, as_object=not isinstance(response, dict))
        if not stream:
            return _build(response, data)
        chunks = [_build(response, chunk, chunk=True) for chunk in _chunks(data, include_usage)]
        return AsyncStream(chunks) if self.asynchronous else Stream(chunks)

    def create(self, upstream, args, kwargs):
        messages, kwargs, stream, include_usage = self._begin(args, kwargs)
        self.chat.outgoing(messages)
        usage = None
        while True:
            response = upstream(messages=self.chat.request, **kwargs)
            data = _dump(response)
            final = self.chat.incoming(self._message(data))
            usage = _add(usage, data.get("usage"))
            if final is not None:
                return self._end(response, data, final, usage, stream, include_usage)

    async def acreate(self, upstream, args, kwargs):
        messages, kwargs, stream, include_usage = self._begin(args, kwargs)
        await self.chat.aoutgoing(messages)
        usage = None
        while True:
            response = await upstream(messages=self.chat.request, **kwargs)
            data = _dump(response)
            final = await self.chat.aincoming(self._message(data))
            usage = _add(usage, data.get("usage"))
            if final is not None:
                return self._end(response, data, final, usage, stream, include_usage)

    def guarded(self, upstream):
        """`upstream` (a chat-completions `create`) under this session."""
        if self.asynchronous:

            async def create(*args, **kwargs):
                return await self.acreate(upstream, args, kwargs)

        else:

            def create(*args, **kwargs):
                return self.create(upstream, args, kwargs)

        create.sensys = self
        return create


def _is_async(function) -> bool:
    return inspect.iscoroutinefunction(function) or inspect.iscoroutinefunction(inspect.unwrap(function))


def _session(compiled, upstream, guard, session, asynchronous, model, env, backend, store, journal, options) -> Sensys:
    if guard is None:
        guard = compiled.guard(env=env, model=model, backend=backend, store=store, journal=journal)
    if asynchronous is None:
        asynchronous = _is_async(upstream)
    return Sensys(compiled, guard, session, asynchronous, options)


def wrap_create(
    create, compiled, *, model=None, env=None, session: str | None = None, agent_id: str | None = None,
    guard=None, journal=None, backend: str = "reference", store=None, retries: int = 2,
    refusal: str = REFUSAL, on_verdict=None, asynchronous: bool | None = None,
):
    """Guard a function that takes chat-completions keyword arguments
    (`messages=`, `model=`, `tools=`, ...) and returns a chat completion,
    such as `litellm.completion`. Returns the guarded function; its
    `.sensys` is the session. The options are those of `wrap`."""
    options = {"retries": retries, "refusal": refusal, "agent_id": agent_id, "on_verdict": on_verdict}
    state = _session(compiled, create, guard, session, asynchronous, model, env, backend, store, journal, options)
    return state.guarded(create)


def wrap(
    client, compiled, *, model=None, env=None, session: str | None = None, agent_id: str | None = None,
    guard=None, journal=None, backend: str = "reference", store=None, retries: int = 2,
    refusal: str = REFUSAL, on_verdict=None, asynchronous: bool | None = None,
):
    """`client` with `chat.completions.create` under the program
    `compiled`. Everything else on the client works as before, except the
    other ways to call a model (`responses`, `beta`, ...), which raise:
    they would not be checked.

    - `model`: the decision model (see `Compiled.guard`).
    - `session`: the session's id (default: a new random one).
    - `guard`: an open guard to share, instead of `model`, `env`,
      `journal`, `backend` and `store`. Agents that should see each
      other's history share a guard and a `session`.
    - `agent_id`: a label written on every event.
    - `retries`: how many times the model is asked again when its reply
      is refused. `refusal`: the reply the caller gets after that.
    - `on_verdict`: called with every `Verdict`.
    - `asynchronous`: set it when the wrapper cannot tell that `create`
      is a coroutine function.
    """
    try:
        upstream = client.chat.completions.create
    except AttributeError:
        raise SensysError("wrap needs a client with `chat.completions.create`; see `wrap_create`") from None
    options = {"retries": retries, "refusal": refusal, "agent_id": agent_id, "on_verdict": on_verdict}
    state = _session(compiled, upstream, guard, session, asynchronous, model, env, backend, store, journal, options)
    return Wrapped(client, state)


def _unguarded(name: str):
    return SensysError(f"`{name}` is not guarded by sensys; a wrapped client guards `chat.completions.create` only")


class Wrapped:
    """A client whose `chat.completions.create` is guarded."""

    def __init__(self, client, state: Sensys):
        self._client, self.sensys = client, state
        self.chat = _Chat(client, state)

    def __getattr__(self, name: str):
        if name in _UNGUARDED:
            raise _unguarded(name)
        value = getattr(self._client, name)
        if name in ("with_options", "copy"):
            # These make a new client: keep it under the same session.
            return lambda *args, **kwargs: Wrapped(value(*args, **kwargs), self.sensys)
        return value

    def __enter__(self):
        self._client.__enter__()
        return self

    def __exit__(self, *exc):
        return self._client.__exit__(*exc)

    async def __aenter__(self):
        await self._client.__aenter__()
        return self

    async def __aexit__(self, *exc):
        return await self._client.__aexit__(*exc)


class _Chat:
    def __init__(self, client, state: Sensys):
        self._client, self._state = client, state

    @property
    def completions(self):
        return _Completions(self._client.chat.completions, self._state)

    def __getattr__(self, name: str):
        if name in _UNGUARDED_CHAT:
            raise _unguarded(f"chat.{name}")
        return getattr(self._client.chat, name)


class _Completions:
    def __init__(self, completions, state: Sensys):
        self._completions, self._state = completions, state

    @property
    def create(self):
        return self._state.guarded(self._completions.create)

    def __getattr__(self, name: str):
        if name in _UNGUARDED_CHAT:
            raise _unguarded(f"chat.completions.{name}")
        return getattr(self._completions, name)
