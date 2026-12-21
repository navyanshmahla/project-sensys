"""Compiled programs: the core IR artifact, warnings and decisions."""

from __future__ import annotations

import json
import os
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from decimal import Decimal
from fractions import Fraction
from pathlib import Path as FilePath

from . import _native
from ._native import SensysError
from .values import Duration, Percent, duration, exact


def native(fn, *args):
    """Call the engine; its JSON error list becomes a readable SensysError
    with the list in `.errors`."""
    try:
        return fn(*args)
    except SensysError as e:
        try:
            errors = json.loads(e.args[0])
        except (ValueError, IndexError, TypeError):
            raise
        lines = []
        for err in errors:
            if "rendered" in err:
                lines.append(err["rendered"].rstrip())
                continue
            where = ""
            if "line" in err:
                where = f"{err.get('file', '<source>')}:{err['line']}: "
            scope = " ".join(f"{k} `{err[k]}`" for k in ("rule", "query") if err.get(k))
            lines.append(f"{where}{scope + ': ' if scope else ''}{err['message']}")
        error = SensysError("\n".join(lines))
        error.errors = errors
        raise error from None


class Missing:
    """A value that is absent (MISSING), as opposed to null."""

    def __repr__(self):
        return "MISSING"


MISSING = Missing()


def _decode(value):
    if isinstance(value, dict):
        if "$number" in value:
            n = Fraction(value["$number"])
            return n.numerator if n.denominator == 1 else n
        if "$timestamp" in value:
            return int(value["$timestamp"])
        if "$duration" in value:
            return Duration(int(value["$duration"]))
        if "$missing" in value:
            return MISSING
        return {k: _decode(v) for k, v in value.items()}
    if isinstance(value, list):
        return [_decode(v) for v in value]
    return value


def _encode(value):
    """A Python value as evaluation input: exact numbers, nanosecond times."""
    if value is None or isinstance(value, (bool, str)):
        return value
    if isinstance(value, int):
        return value
    if isinstance(value, float):
        return value  # read from its JSON text, so 0.1 is 1/10
    if isinstance(value, (Fraction, Decimal, Percent)):
        n = exact(value)
        return f"{n.numerator}/{n.denominator}"
    if isinstance(value, datetime):
        if value.tzinfo is None:
            raise SensysError("timestamps must be timezone-aware datetimes (or integer nanoseconds)")
        delta = value - datetime(1970, 1, 1, tzinfo=timezone.utc)
        return (delta.days * 86_400 + delta.seconds) * 1_000_000_000 + delta.microseconds * 1_000
    if isinstance(value, (timedelta, Duration)):
        return duration(value).nanoseconds
    if isinstance(value, dict):
        return {k: _encode(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_encode(v) for v in value]
    raise SensysError(f"{value!r} cannot be passed to evaluate()")


def tool_event(
    tool: str,
    *,
    step: int,
    timestamp,
    status: str = "proposed",
    tool_call_id: str | None = None,
    args: dict | None = None,
    result: dict | None = None,
    error=None,
    agent_id: str | None = None,
    run_id: str | None = None,
    context=None,
    judgments: dict | None = None,
    withheld: bool | None = None,
) -> dict:
    """One tool call, for `Compiled.evaluate`. `timestamp` is a timezone-aware
    datetime or integer nanoseconds.

    For programs with content policies: `context` lists the ids of the items
    in the model's context, `judgments` holds a model's answers about this
    event (`{"pricing": True}` or `{"pricing": (True, 0.93)}`), and
    `withheld=True` marks a completed call whose result the model never saw."""
    event = {
        "tool": tool,
        "status": status,
        "step": step,
        "timestamp": timestamp,
        "tool_call_id": tool_call_id or f"{tool}-{step}",
        "args": args or {},
    }
    if status == "completed":
        event["result"] = result or {}
    elif result is not None:
        raise SensysError("only completed calls have a result")
    if error is not None:
        event["error"] = error
    if withheld is not None:
        event["withheld"] = withheld
    return _labelled(event, agent_id, run_id, context, judgments)


def message_event(
    text: str,
    *,
    sender: str,
    step: int,
    timestamp,
    id: str | None = None,
    to: str | None = None,
    agent_id: str | None = None,
    run_id: str | None = None,
    context=None,
    judgments: dict | None = None,
) -> dict:
    """One message, for a program that called `Program.messages()`. `sender`
    is who wrote it: "user", "agent", "system" or any name. `context` and
    `judgments` are as in `tool_event`."""
    event = {"kind": "message", "id": id or f"message-{step}", "step": step, "timestamp": timestamp,
             "from": sender, "text": text}
    if to is not None:
        event["to"] = to
    return _labelled(event, agent_id, run_id, context, judgments)


def _labelled(event: dict, agent_id, run_id, context, judgments) -> dict:
    for key, value in (("agent_id", agent_id), ("run_id", run_id)):
        if value is not None:
            event[key] = value
    if context is not None:
        event["context"] = list(context)
    if judgments is not None:
        answers = {}
        for name, answer in judgments.items():
            if isinstance(answer, bool):
                answer = (answer, 1)
            if isinstance(answer, (tuple, list)):
                answer = {"answer": answer[0], "score": answer[1]}
            answers[name] = answer
        event["judgments"] = answers
    return event


@dataclass(frozen=True)
class RuleResult:
    id: str
    outcome: str  # not_applicable, pass, fail, missing, error
    emitted: object
    fault: object


@dataclass(frozen=True)
class OutputExplanation:
    """Why one output got its value."""

    value: object
    deciding: list  # ids of the rules that emitted the final value
    overridden: list  # ids of the rules that emitted something else
    defaulted: bool  # no rule emitted; the output's default applied
    conflict: bool  # the rules that emitted did not agree
    # One dict per deciding rule: rule, outcome, check (as written), found.
    reasons: list = ()
    message: str = ""  # the reasons as text


@dataclass(frozen=True)
class Decision:
    """The result of one decision.

    `malformed` lists why the event was refused (an unknown tool, a wrongly
    typed argument, a step that does not increase, ...). Then no rule ran and
    every output has the program's malformed value."""

    outputs: dict
    rules: list
    malformed: list  # dicts with `reason` and `message`
    explanation: dict  # output name -> OutputExplanation
    notes: list  # dicts with `note`, e.g. unknown_agent

    @property
    def decision(self) -> str:
        return self.outputs["decision"]

    @property
    def reason(self) -> str:
        """Why, in words: the deciding policy, the check that failed and
        what it found. Built by the engine, so the same decision always
        reads the same; fit to hand back to the agent."""
        return "\n".join(o.message for o in self.explanation.values())

    @property
    def reasons(self) -> list:
        """`reason` as data: one dict per deciding policy."""
        return [r for o in self.explanation.values() for r in o.reasons]


def _decision(result: dict) -> Decision:
    return Decision(
        outputs=_decode(result["outputs"]),
        rules=[RuleResult(r["id"], r["outcome"], _decode(r["emitted"]), r["fault"]) for r in result["rules"]],
        malformed=result["malformed"],
        explanation={
            name: OutputExplanation(
                _decode(o["value"]), o["deciding"], o["overridden"], o["defaulted"], o["conflict"],
                o.get("reasons", []), o.get("message", ""),
            )
            for name, o in result["explanation"]["outputs"].items()
        },
        notes=result["explanation"]["notes"],
    )


@dataclass(frozen=True)
class Warning:
    kind: str
    message: str
    policies: list
    primary: bool
    sources: list  # dicts with file?, line, column, text


@dataclass(frozen=True)
class Report:
    warnings: list
    text: str

    def __str__(self):
        return self.text

    def __len__(self):
        return sum(1 for w in self.warnings if w.primary)


class Compiled:
    """A compiled program: the core IR artifact `{format, program}`."""

    def __init__(self, artifact: str):
        self._artifact = artifact
        self.artifact = json.loads(artifact)

    @property
    def ir(self) -> dict:
        """The core IR program."""
        return self.artifact["program"]

    def to_json(self, indent: int | None = 2) -> str:
        return json.dumps(self.artifact, indent=indent, sort_keys=True)

    def to_cbor(self) -> bytes:
        return native(_native.to_cbor, self._artifact)

    def without_origins(self) -> "Compiled":
        """The same program without source locations, to compare programs
        written in different front ends."""
        return Compiled(native(_native.strip_origins, self._artifact))

    @property
    def judgments(self) -> list:
        """The questions the program asks of a model, and the events each
        must be answered on: `[{name, question, system?, on: [{kind, tool?,
        content}]}]`. `system` is the system prompt the program sets for
        the model. The engine runs no model; whoever does writes each
        answer on the event as `judgments`."""
        return json.loads(native(_native.judgments, self._artifact))

    def check(self) -> Report:
        """Compile-time warnings: dead, covered, conflicting policies, ..."""
        return _report(native(_native.check, self._artifact))

    def evaluate(self, event: dict, history=(), env: dict | None = None) -> Decision:
        """Decide a proposed tool call (see `tool_event`) given earlier calls.

        `history` must be a valid log (steps increase, ids are unique); if it
        is not, this raises. A bad `event` does not raise: it is decided as
        malformed (see `Decision.malformed`)."""
        payload = {"event": _encode(event), "history": [_encode(e) for e in history], "environment": _encode(env or {})}
        result = json.loads(native(_native.evaluate, self._artifact, json.dumps(payload)))
        return _decision(result)

    def runtime(self, env: dict | None = None, backend: str = "reference", store=None) -> "Runtime":
        """Load the program for a deployment whose environment is `env`.
        The runtime keeps each session's history (see `Runtime`).

        `backend` is "reference" (rescans the session's log on every
        decision) or "dbsp" (incremental; only in builds with the `dbsp`
        feature). Both decide the same.

        `store` is a directory to keep the state in; it implies the dbsp
        backend. The runtime starts from the directory's last
        `checkpoint()`, if it has one."""
        return Runtime(self, env, backend, store)

    def guard(self, env: dict | None = None, model=None, backend: str = "reference", store=None, journal=None):
        """Load the program behind a guard (see `sensys.guard`): it builds
        the events from what happened, asks the decision model `model`,
        tracks the model's context and applies each decision."""
        from .guard import Guard

        return Guard(self, env, model, backend, store, journal)

    def session(self, id: str = "", env: dict | None = None, backend: str = "reference") -> "Session":
        """One session on a new runtime: `compiled.runtime(env).session(id)`."""
        return self.runtime(env, backend).session(id)

    def eval_traces(
        self, *paths, env: dict | None = None, max_examples: int = 5, backend: str = "reference"
    ) -> "TraceReport":
        """Replay recorded traces (see `Runtime.replay`) on a new runtime."""
        return self.runtime(env, backend).replay(*paths, max_examples=max_examples)

    def __eq__(self, other):
        return isinstance(other, Compiled) and self.to_json() == other.to_json()

    __hash__ = None

    def __repr__(self):
        return f"Compiled({self.ir['id']!r}, {len(self.ir['rules'])} rules)"


def _report(text: str) -> Report:
    report = json.loads(text)
    warnings = [
        Warning(f["kind"], f["message"], f["policies"], f["primary"], f.get("sources", []))
        for f in report["findings"]
    ]
    return Report(warnings, report["text"])


class TraceReport(dict):
    """What a program decided over recorded traces: counts of events,
    decisions per output, and per rule its outcomes and first failures.
    A dict (`report["rules"][0]["fail"]`); `str(report)` is the text form."""

    def __str__(self):
        return self["text"]


class Runtime:
    """A program loaded for one deployment. It keeps each session's history,
    so a decision only needs the new event.

    `warnings` is the check report for this deployment: `env` values are
    known here, so it also finds what only these values make impossible."""

    def __init__(self, compiled: Compiled, env: dict | None = None, backend: str = "reference", store=None):
        if store is not None:
            store, backend = os.fspath(store), "dbsp"
        self._native = native(
            _native.Runtime, compiled._artifact, json.dumps(_encode(env or {})), backend, store
        )
        self.warnings = _report(self._native.warnings())

    def session(self, id: str = "") -> "Session":
        return Session(self, id)

    def decide(self, session: str, event: dict) -> Decision:
        """Decide a proposed tool call against the session's history. Nothing
        is stored. A bad event is decided as malformed, as in `evaluate`."""
        return _decision(json.loads(native(self._native.decide, session, json.dumps(_encode(event)))))

    def checkpoint(self) -> None:
        """Save every session's state to the runtime's `store`. A runtime
        opened later on the same directory continues from here; events
        appended after the last checkpoint must be appended again."""
        native(self._native.checkpoint)

    def append(self, session: str, event: dict) -> None:
        """Add a completed or failed call to the session's history. Raises
        `SensysError` when the event cannot follow that history (its step
        does not increase, its id repeats, it breaks the schema, ...)."""
        native(self._native.append, session, json.dumps(_encode(event)))

    def close_session(self, session: str) -> None:
        """Forget a session's history."""
        self._native.close_session(session)

    def replay(self, *paths, max_examples: int = 5) -> TraceReport:
        """Replay trace files: JSON Lines, one tool event per line, in
        recorded order. `run_id` names an event's session. Proposed events
        are decided; completed and failed events become history."""
        text = native(self._native.replay, [str(p) for p in paths], max_examples)
        return TraceReport(json.loads(text))


class Session:
    """One session of a `Runtime`."""

    def __init__(self, runtime: Runtime, id: str):
        self.runtime, self.id = runtime, id

    def decide(self, event: dict) -> Decision:
        return self.runtime.decide(self.id, event)

    def append(self, event: dict) -> None:
        self.runtime.append(self.id, event)

    def close(self) -> None:
        self.runtime.close_session(self.id)


def load(source: str | FilePath, *, id: str = "default", version: str = "0.1.0", environment_id: str = "default") -> Compiled:
    """Compile `.sensys` source, given as text or as a path."""
    path = "<source>"
    if isinstance(source, FilePath) or (isinstance(source, str) and source.endswith(".sensys") and "\n" not in source):
        path = str(source)
        source = FilePath(source).read_text()
    return Compiled(native(_native.compile_source, source, path, id, version, environment_id))
