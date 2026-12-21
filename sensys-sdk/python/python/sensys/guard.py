"""The runtime core: a guard keeps each session for you.

    guard = compiled.guard(model=s.DecisionModel("http://localhost:8080", "jev-latest"))
    run = guard.session("run-42")

    v = run.call("send_email", {"to": "a@b.c", "body": "hi"}, id="c1")
    if v.allowed:
        v = run.result("c1", send(...))      # may the model see the result
    v = run.message("agent", "...")           # may it be delivered

Where `Runtime` takes whole events, a guard takes what happened and builds
the event: it numbers the steps, remembers each call until its result,
tracks what is in the model's context (everything it was shown this
session), asks the decision model the
program's questions and writes the answers on the event, keeps a refused
result as withheld and drops a refused message. On a `Verdict` that is not
`allowed`, give its `reason` to the model in place of what was refused.

It is not a proxy and calls no agent model: a host tells it what happened.
"""

from __future__ import annotations

import asyncio
import inspect
import json
import os
from dataclasses import dataclass, field

from . import _native
from ._native import SensysError
from .compiled import _encode, native


@dataclass(frozen=True)
class DecisionModel:
    """A decision model behind a decisions API: one POST of `{model, state,
    questions}` per piece of content, a yes-probability per question back.

    `path` is `/v1/systemone` unless given (some servers use
    `/v1/decisions`). A failed request is tried again `retries` times, all
    within `timeout` seconds. `max_state_chars` is the longest content the
    model takes: longer content is asked about in overlapping pieces, and
    the most-yes piece answers."""

    base_url: str
    model: str
    api_key: str | None = None
    path: str | None = None
    retries: int = 2
    timeout: float = 10.0
    max_state_chars: int | None = None

    def _config(self) -> str:
        return json.dumps({k: v for k, v in vars(self).items() if v is not None})


@dataclass(frozen=True)
class Verdict:
    """What the guard says about one event."""

    decision: str  # allow, warn, require_human_approval or block
    allowed: bool  # go on: run the call, show the result, deliver the message
    held: bool  # not allowed until a person approves
    reason: str  # why, in words; give it to the model in place of what was refused
    reasons: list = field(default_factory=list)  # the same as data
    unanswered: list = field(default_factory=list)  # [{name, error}]: questions the model did not answer
    malformed: list = field(default_factory=list)  # why the event itself was refused
    stored: bool = False  # it is in the session's history
    withheld: bool = False  # a result that is kept but that the model must not see
    decided: bool = True  # some policy ran (False: only recorded)
    event: dict = field(default_factory=dict)  # the event as the engine got it
    raw: dict | None = None  # the engine's whole decision


def _answers(answers) -> dict:
    """A callable's answers as the native side takes them."""
    out = {}
    for name, answer in (answers or {}).items():
        if isinstance(answer, bool):
            answer = 1.0 if answer else 0.0
        if answer is not None:
            out[name] = {"p": float(answer)}
    return out


def _unanswered(questions: list, error: str) -> dict:
    return {q["name"]: {"error": error} for q in questions}


class Guard:
    """A program loaded for one deployment, with its sessions.

    `model` answers the program's questions (marks with `ask=`): a
    `DecisionModel`, or a callable `(state, questions) -> {name:
    probability}` where `questions` is `[{name, question, system}]` and a
    probability is the chance of yes (a bool also works). A question it
    leaves out, or an exception, is no answer: the policy then takes its
    `on_missing` decision, and the verdict lists it in `unanswered`. The
    callable may be an `async def`; that works with the async methods only.

    `journal` is a file every event and verdict is appended to (see
    `verify_journal`, `replay_journal`). `store` is a directory for
    `checkpoint()`; it implies the dbsp backend.

    A guard belongs to the thread that made it."""

    def __init__(self, compiled, env=None, model=None, backend="reference", store=None, journal=None):
        if store is not None:
            store, backend = os.fspath(store), "dbsp"
        self._decisions = self._model = None
        if isinstance(model, DecisionModel):
            self._decisions = native(_native.Decisions, model._config())
        elif callable(model):
            self._model = model
        elif model is not None:
            raise SensysError("model is a DecisionModel or a callable (state, questions) -> {name: probability}")
        self._native = native(
            _native.Guard, compiled._artifact, json.dumps(_encode(env or {})), backend, store,
            None if journal is None else os.fspath(journal),
        )
        self.warnings = self._native.warnings()

    def session(self, id: str = "") -> "GuardSession":
        return GuardSession(self, id)

    def checkpoint(self) -> None:
        """Save every session to the `store`. A guard opened later on the
        same directory continues from here; what came after is gone."""
        native(self._native.checkpoint)

    def _prepare(self, session: str, input: dict, agent_id, timestamp):
        options = {"agent_id": agent_id}
        if timestamp is not None:
            options["timestamp"] = _encode(timestamp)
        return native(self._native.prepare, session, json.dumps(_encode(input)), json.dumps(options))

    def _commit(self, pending, answers: dict) -> Verdict:
        return Verdict(**json.loads(native(self._native.commit, pending, json.dumps(answers))))

    def _submit(self, session: str, input: dict, agent_id, timestamp) -> Verdict:
        pending = self._prepare(session, input, agent_id, timestamp)
        questions = json.loads(pending.questions)
        if not questions:
            answers = {}
        elif self._decisions is not None:
            answers = json.loads(self._decisions.ask(pending.state, pending.questions))
        elif self._model is not None:
            try:
                answers = self._model(pending.state, questions)
                if inspect.isawaitable(answers):
                    getattr(answers, "close", lambda: None)()
                    raise TypeError("an async decision model needs the async methods (acall, aresult, amessage)")
                answers = _answers(answers)
            except Exception as error:  # the model failing is no answer, not a crash
                answers = _unanswered(questions, f"{type(error).__name__}: {error}")
        else:
            answers = _unanswered(questions, "no decision model is configured")
        return self._commit(pending, answers)

    async def _asubmit(self, session: str, input: dict, agent_id, timestamp) -> Verdict:
        """`_submit` that does not hold the event loop while the model
        answers: the request, or a plain callable, runs in a thread."""
        pending = self._prepare(session, input, agent_id, timestamp)
        questions = json.loads(pending.questions)
        if not questions:
            answers = {}
        elif self._decisions is not None:
            answers = json.loads(await asyncio.to_thread(self._decisions.ask, pending.state, pending.questions))
        elif self._model is not None:
            try:
                if inspect.iscoroutinefunction(self._model):
                    answers = await self._model(pending.state, questions)
                else:
                    answers = await asyncio.to_thread(self._model, pending.state, questions)
                    if inspect.isawaitable(answers):
                        answers = await answers
                answers = _answers(answers)
            except Exception as error:
                answers = _unanswered(questions, f"{type(error).__name__}: {error}")
        else:
            answers = _unanswered(questions, "no decision model is configured")
        return self._commit(pending, answers)


def _call(id, tool, args) -> dict:
    return {"call": {"id": id, "tool": tool, "args": args or {}}}


def _result(id, result) -> dict:
    return {"result": {"id": id, "result": {} if result is None else result}}


def _message(sender, text, id, to) -> dict:
    return {"message": {"from": sender, "text": text, "id": id, "to": to}}


class GuardSession:
    """One session of a `Guard`: one instance of an agent. Every method
    takes `agent_id=` and `timestamp=` (a timezone-aware datetime or integer
    nanoseconds; default: now).

    `acall`, `aresult`, `afailed` and `amessage` are the same for async
    code: they do not hold the event loop while the decision model answers.
    Await one before starting the next on the same session."""

    def __init__(self, guard: Guard, id: str):
        self.guard, self.id = guard, id

    def call(self, tool: str, args: dict | None = None, *, id: str, agent_id=None, timestamp=None) -> Verdict:
        """The model proposed a tool call: may it run. `id` names the call
        until its result."""
        return self.guard._submit(self.id, _call(id, tool, args), agent_id, timestamp)

    def result(self, id: str, result=None, *, agent_id=None, timestamp=None) -> Verdict:
        """The call `id` returned: may the model see the result. A refused
        result stays in the history as withheld."""
        return self.guard._submit(self.id, _result(id, result), agent_id, timestamp)

    def failed(self, id: str, error=None, *, agent_id=None, timestamp=None) -> Verdict:
        """The call `id` failed."""
        return self.guard._submit(self.id, {"failed": {"id": id, "error": error}}, agent_id, timestamp)

    def message(
        self, sender: str, text: str, *, id: str | None = None, to: str | None = None,
        agent_id=None, timestamp=None,
    ) -> Verdict:
        """A message was written by `sender` ("user", "agent", "system" or
        any name): may it be delivered. A refused message is not kept."""
        return self.guard._submit(self.id, _message(sender, text, id, to), agent_id, timestamp)

    async def acall(self, tool: str, args: dict | None = None, *, id: str, agent_id=None, timestamp=None) -> Verdict:
        return await self.guard._asubmit(self.id, _call(id, tool, args), agent_id, timestamp)

    async def aresult(self, id: str, result=None, *, agent_id=None, timestamp=None) -> Verdict:
        return await self.guard._asubmit(self.id, _result(id, result), agent_id, timestamp)

    async def afailed(self, id: str, error=None, *, agent_id=None, timestamp=None) -> Verdict:
        return await self.guard._asubmit(self.id, {"failed": {"id": id, "error": error}}, agent_id, timestamp)

    async def amessage(
        self, sender: str, text: str, *, id: str | None = None, to: str | None = None,
        agent_id=None, timestamp=None,
    ) -> Verdict:
        return await self.guard._asubmit(self.id, _message(sender, text, id, to), agent_id, timestamp)

    @property
    def context(self) -> list:
        """The ids in the model's context, oldest first: every result that
        was not withheld and every message delivered. Nothing leaves it
        while the session lives."""
        return self.guard._native.context(self.id)

    def close(self) -> None:
        """Forget the session."""
        self.guard._native.close(self.id)


def verify_journal(path) -> int:
    """Check that a journal is whole (nothing changed, removed, forged or
    reordered) and return how many entries it has. Raises `SensysError`
    naming the first bad line."""
    return native(_native.journal_verify, os.fspath(path))


def journal_head(path) -> str:
    """The hash of a journal's last entry. Kept elsewhere, it proves later
    that the journal was not cut short."""
    return native(_native.journal_head, os.fspath(path))


def replay_journal(compiled, path, env=None, backend="reference") -> dict:
    """Decide every journaled event again with the engine alone, and
    compare: `{entries, decided, mismatches: [{seq, recorded, replayed}]}`.
    The decision model is not called; its answers are on the events."""
    text = native(_native.journal_replay, compiled._artifact, json.dumps(_encode(env or {})), backend, os.fspath(path))
    return json.loads(text)
