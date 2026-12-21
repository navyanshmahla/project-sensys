"""Programs: tools, environment, agents, runtime settings and policies,
built into a draft program and finished by the engine."""

from __future__ import annotations

import json

from ._native import SensysError
from . import _native
from ._origin import call_site
from .compiled import Compiled, native
from dataclasses import dataclass

from .expr import Expr, Names, env, event, lift
from .marks import Mark, score
from .query import Query, Source
from .types import Any, Array, Boolean, Null, Number, Object, String, Type, fields_ir
from .values import ALLOW, BLOCK, decision_ir, duration

CORE_IR_VERSION = 1
_identity = id


class Tool:
    """A declared tool. `.completed` and `.failed` are its past calls,
    aliased by the tool's name until `.as_()` renames them."""

    def __init__(self, name: str, args: dict, result: dict, origin):
        self.name, self._args, self._result, self._origin = name, args, result, origin

    @property
    def completed(self) -> Source:
        return Source(self.name, "completed", self.name)

    @property
    def failed(self) -> Source:
        return Source(self.name, "failed", self.name)

    @property
    def result(self) -> "Target":
        """A policy target: this tool's returned results, decided before
        they enter the model's context."""
        return Target("tool_completed", (self.name,))

    def _ir(self) -> dict:
        return {"name": self.name, "args": fields_ir(self._args), "result": fields_ir(self._result)}

    def __repr__(self):
        return f"Tool({self.name!r})"


@dataclass(frozen=True, eq=False)
class Target:
    """What a policy decides, when it is not one tool's proposed calls:
    `tool.result`, `program.calls`, `program.results`, or messages."""

    kind: str
    # Tool names; `None` is every tool (or not a tool event at all).
    tools: tuple | None = None
    where: Expr | None = None


class Messages:
    """The program's messages. As a policy target it is every message;
    `.by("agent")` narrows it to one sender. `.sent` reads earlier ones."""

    def by(self, sender: str) -> Target:
        return Target("message", where=event["from"] == sender)

    @property
    def sent(self) -> Source:
        return Source(None, None, "message", kind="message")


_PLAIN = {"string": String, "number": Number, "integer": Number, "boolean": Boolean, "null": Null}


def _schema_type(schema) -> Type:
    """A JSON schema as a field type, as far as it has one."""
    if not isinstance(schema, dict):
        return Any
    kind, optional = schema.get("type"), False
    if isinstance(kind, list):  # ["string", "null"]
        optional = "null" in kind
        rest = [k for k in kind if k != "null"]
        kind = rest[0] if len(rest) == 1 else None
    if kind in _PLAIN:
        ty = _PLAIN[kind]
    elif kind == "array":
        ty = Array(_schema_type(schema.get("items")))
    elif kind == "object" and schema.get("properties") and not schema.get("additionalProperties"):
        ty = Object(**_schema_fields(schema))
    else:
        ty = Any
    return ty.optional() if optional else ty


def _schema_fields(schema: dict) -> dict:
    """An object schema's properties as fields; one not `required` is optional."""
    required = schema.get("required") or []
    fields = {}
    for name, inner in (schema.get("properties") or {}).items():
        ty = _schema_type(inner)
        fields[name] = ty if name in required else ty.optional()
    return fields


class Program:
    """A policy program. `id`, `version` and `environment_id` identify the
    compiled artifact, like `sensys compile --bundle-id/--version/--environment-id`."""

    def __init__(self, id: str, version: str = "0.1.0", environment_id: str = "default"):
        self.id, self.version, self.environment_id = id, version, environment_id
        self._tools: list[Tool] = []
        self._env: dict = {}
        self._agents: list[str] = []
        self._runtime = {
            "unmatched_tool": BLOCK,
            "malformed_event": BLOCK,
            "missing_value": BLOCK,
            "evaluation_error": BLOCK,
            "max_lateness": None,
            "unmatched_result": ALLOW,
            "unmatched_message": ALLOW,
        }
        self._rules: list = []  # (id, build): the rule is built again at draft()
        self._marks: list[Mark] = []
        self._system: str | None = None
        self._messages = False
        self._decides: set[str] = set()

    def tool(self, name: str, args: dict | None = None, result: dict | None = None) -> Tool:
        if any(t.name == name for t in self._tools):
            raise SensysError(f"tool `{name}` declared twice")
        tool = Tool(name, dict(args or {}), dict(result or {}), call_site())
        self._tools.append(tool)
        return tool

    def tools_from(self, tools, result: dict | None = None) -> dict:
        """Declare the tools an agent already gives its model: the
        chat-completions `tools=[...]` list. Each function tool is declared
        with its JSON-schema parameters as argument types, and the result
        `{"text": String}` (or `result`), which is where the client wrapper
        puts a tool message's content. Returns `{name: Tool}`.

        A part of a schema with no plain equivalent (`anyOf`, `$ref`, an
        object with free keys) becomes `Any`: accepted, not checked."""
        from .chat import plain

        declared = {}
        for tool in plain(list(tools)):
            body = tool.get("function") or tool.get("custom") or {}
            name = body.get("name")
            if not name:
                raise SensysError("a tool in `tools` has no name")
            if "function" in tool:
                args = _schema_fields(body.get("parameters") or {})
            else:
                args = {"input": String}
            declared[name] = self.tool(name, args=args, result=dict(result) if result is not None else {"text": String})
        return declared

    def messages(self) -> Messages:
        """Declare that the session's log holds messages (see
        `s.message_event`), and get a handle to write policies on them."""
        self._messages = True
        return Messages()

    @property
    def calls(self) -> Target:
        """A policy target: every tool's proposed calls."""
        return Target("tool_proposed")

    @property
    def results(self) -> Target:
        """A policy target: every tool's returned results."""
        return Target("tool_completed")

    def decision_model(self, *, system: str) -> None:
        """The system prompt for the model that answers this program's
        questions (marks with `ask=`). A mark's own `system=` replaces it
        for that mark. The engine does not run the model: the prompt
        travels in the compiled program, and `Compiled.judgments` hands it
        to whoever does."""
        if not isinstance(system, str) or not system.strip():
            raise SensysError("decision_model: `system` is a non-empty string")
        self._system = system

    def mark(
        self, name: str, *, tools=(), regex: str | None = None, ask: str | None = None, min_score=None,
        system: str | None = None,
    ) -> Mark:
        """A named fact about content (see `sensys.marks`). `tools`: all
        that these tools return. `regex`: the content matches it. `ask`: a
        model said yes to this question, with at least `min_score` (0 to 1)
        if given; `system` is that model's system prompt for this question
        (default: the program's, see `decision_model`)."""
        if system is not None and ask is None:
            raise SensysError(f"mark `{name}`: system goes with ask=")
        if system is not None and (not isinstance(system, str) or not system.strip()):
            raise SensysError(f"mark `{name}`: system is a non-empty string")
        if any(m.name == name for m in self._marks):
            raise SensysError(f"mark `{name}` declared twice")
        if not name.isidentifier():
            raise SensysError(f"mark name `{name}` must be an identifier")
        tools = tuple(tools) if isinstance(tools, (list, tuple)) else (tools,)
        for tool in tools:
            if not isinstance(tool, Tool) or tool not in self._tools:
                raise SensysError(f"mark `{name}`: `tools` are tools declared on this program")
        if not tools and regex is None and ask is None:
            raise SensysError(f"mark `{name}` needs tools=, regex= or ask=")
        if min_score is not None and ask is None:
            raise SensysError(f"mark `{name}`: min_score goes with ask=")
        if regex is not None and not isinstance(regex, str):
            raise SensysError(f"mark `{name}`: regex is a string")
        mark = Mark(
            self, name, tuple(t.name for t in tools), regex, ask,
            None if min_score is None else score(min_score), call_site(), system,
        )
        self._marks.append(mark)
        return mark

    def env(self, **fields) -> Expr:
        """Declare environment fields; returns `env` for reading them."""
        for name in fields:
            if name in self._env:
                raise SensysError(f"environment field `{name}` declared twice")
        self._env.update(fields)
        return env

    def agents(self, *agent_ids: str) -> None:
        self._agents.extend(agent_ids)

    def runtime(
        self,
        unmatched_tool: str | None = None,
        malformed_event: str | None = None,
        missing_value: str | None = None,
        evaluation_error: str | None = None,
        max_lateness=None,
        unmatched_result: str | None = None,
        unmatched_message: str | None = None,
    ) -> None:
        """Defaults, as the `.sensys` RUNTIME block. Unset values stay BLOCK,
        except `unmatched_result` and `unmatched_message` (a returned result
        or a message no policy applies to), which stay ALLOW."""
        for key, value in [
            ("unmatched_tool", unmatched_tool),
            ("malformed_event", malformed_event),
            ("missing_value", missing_value),
            ("evaluation_error", evaluation_error),
            ("unmatched_result", unmatched_result),
            ("unmatched_message", unmatched_message),
        ]:
            if value is not None:
                decision_ir(value)
                self._runtime[key] = value
        if max_lateness is not None:
            self._runtime["max_lateness"] = str(duration(max_lateness).nanoseconds)

    def policy(
        self,
        id: str,
        *,
        on,
        require=(),
        where=(),
        lets: dict | None = None,
        on_pass: str,
        on_fail: str,
        on_missing: str | None = None,
        on_error: str | None = None,
        description: str = "",
    ) -> None:
        """A policy: when every `where` holds, every `require` must hold.
        `lets` names the queries it reads, in order.

        `on` says what it decides: a tool (its proposed calls), a list of
        tools, `tool.result` (a returned result, before it enters the
        context), `program.calls`, `program.results`, or messages
        (`program.messages()`, or `.by("agent")`). For a result or a message,
        BLOCK means it is withheld or not delivered."""
        origin = call_site()
        kind, tools, narrowed = self._target(id, on)
        if any(rule_id == id for rule_id, _ in self._rules):
            raise SensysError(f"policy `{id}` declared twice")
        filters = [lift(e) for e in _list(where)]
        if narrowed is not None:
            filters.insert(0, narrowed)
        if tools is not None and len(tools) > 1:
            filters.insert(0, event.tool.in_(list(tools)))
        checks = [lift(e) for e in _list(require)]
        lets = dict(lets or {})
        for name, query in lets.items():
            if not isinstance(query, Query):
                raise SensysError(f"policy `{id}`: let `{name}` is not a query")
        self._decides.add(kind)

        def build() -> dict:
            names = Names(kind, self)
            named = dict(lets)
            for name, query in lets.items():
                names[_identity(query)] = name  # `id` is shadowed here
            # Queries a mark built name themselves.
            for expr in filters + checks:
                for query, _ in expr._queries():
                    auto = getattr(query, "_auto_name", None)
                    if auto is None or _identity(query) in names:
                        continue
                    if auto in lets:
                        raise SensysError(f"policy `{id}`: the name `{auto}` is taken by a mark's query")
                    named.setdefault(auto, query)
                    names[_identity(query)] = auto
            # The same mark asked twice is one query.
            queries = [{"name": name, "query": q._query_ir(names)} for name, q in named.items()]
            matching = []
            if tools is not None and len(tools) == 1:
                matching = [{"path": ["tool"], "value": {"type": "string", "value": tools[0]}}]
            trigger = {"kind": kind, "filters": [e._ir(names) for e in filters]}
            if matching:
                trigger["matching"] = matching
            return {
                "id": id,
                "description": description,
                "trigger": trigger,
                "queries": queries,
                "check": [e._ir(names) for e in checks],
                "case": {
                    "pass": decision_ir(on_pass),
                    "fail": decision_ir(on_fail),
                    # None: the runtime default, filled in by draft().
                    "missing": on_missing and decision_ir(on_missing),
                    "error": on_error and decision_ir(on_error),
                },
                "emit": "decision",
                "origins": _strip(
                    {
                        "rule": origin,
                        "filters": [e._origin for e in filters],
                        "checks": [_shown(e, names) for e in checks],
                        "lets": {name: q._origin for name, q in named.items()},
                        "pass": origin,
                        "fail": origin,
                    }
                ),
            }

        build()  # Errors show here, at the policy; draft() builds it again.
        self._rules.append((id, build))

    def _target(self, id: str, on):
        """`on` as (event kind, tool names or None, extra filter)."""
        if isinstance(on, Messages):
            on = Target("message")
        if isinstance(on, (list, tuple)):
            parts = [self._target(id, one) for one in on]
            kinds = {kind for kind, _, _ in parts}
            if len(kinds) != 1 or any(tools is None or where is not None for _, tools, where in parts):
                raise SensysError(f"policy `{id}`: a list for `on` holds tools, or tool results")
            names = tuple(dict.fromkeys(name for _, tools, _ in parts for name in tools))
            return kinds.pop(), names, None
        if isinstance(on, Tool):
            on = Target("tool_proposed", (on.name,))
        if not isinstance(on, Target):
            raise SensysError(f"policy `{id}`: `on` must be a tool declared on this program")
        declared = {t.name for t in self._tools}
        if on.tools is not None and not set(on.tools) <= declared:
            raise SensysError(f"policy `{id}`: `on` must be a tool declared on this program")
        if on.kind == "message" and not self._messages:
            raise SensysError(f"policy `{id}`: call Program.messages() to write policies on messages")
        return on.kind, on.tools, on.where

    def draft(self) -> dict:
        """The draft program the engine finishes (`core_ir::draft`)."""
        # Content policies need more of an event than tool-call policies do.
        content = bool(self._marks or self._messages or self._decides - {"tool_proposed"})
        asked = [m for m in self._marks if m._ask is not None]
        spec = {"tools": [t._ir() for t in self._tools]}
        if content:
            spec.update(messages=self._messages, withheld=True, context=True)
            spec["judgments"] = [{"name": m.name, "question": m._ask} for m in asked]
        kinds = json.loads(native(_native.event_kinds, json.dumps(spec)))
        for kind in kinds:
            for variant in kind.get("variants", []):
                origin = next(t._origin for t in self._tools if t.name == variant["key"])
                if origin:
                    variant["origin"] = origin
        runtime = {"malformed": {"decision": decision_ir(self._runtime["malformed_event"])}}
        if self._runtime["max_lateness"] is not None:
            runtime["max_lateness"] = self._runtime["max_lateness"]
        output = {"name": "decision", "kind": "decision", "default": decision_ir(self._runtime["unmatched_tool"])}
        if content:
            result = decision_ir(self._runtime["unmatched_result"])
            output["defaults"] = {"tool_completed": result, "tool_failed": result}
            if self._messages:
                output["defaults"]["message"] = decision_ir(self._runtime["unmatched_message"])
        judgments = []
        for m in asked:
            judgment = {"name": m.name, "question": m._ask}
            # Read here, so decision_model() may come after the marks.
            system = m._system if m._system is not None else self._system
            if system is not None:
                judgment["system"] = system
            if m._origin:
                judgment["origin"] = m._origin
            judgments.append(judgment)
        draft = {
            "version": CORE_IR_VERSION,
            "id": self.id,
            "label": self.version,
            "environment_id": self.environment_id,
            "event_kinds": kinds,
            "environment": fields_ir(self._env),
            "agents": self._agents,
            "outputs": [output],
            "rules": [self._finish_case(build()) for _, build in self._rules],
            "runtime": runtime,
        }
        if judgments:
            draft["judgments"] = judgments
        return draft

    def _finish_case(self, rule: dict) -> dict:
        case = dict(rule["case"])
        if case["missing"] is None:
            case["missing"] = decision_ir(self._runtime["missing_value"])
        if case["error"] is None:
            case["error"] = decision_ir(self._runtime["evaluation_error"])
        return {**rule, "case": case}

    def compile(self) -> Compiled:
        """Plan, type and check the program."""
        return Compiled(native(_native.finish_draft, json.dumps(self.draft())))


def _shown(expr: Expr, names: Names):
    """A check's origin, with how a decision's reason should word it."""
    text = expr._text(names)
    if expr._origin is None or text is None:
        return expr._origin
    return {**expr._origin, "shown": text}


def _list(value):
    if isinstance(value, (list, tuple)):
        return list(value)
    return [value]


def _strip(origins: dict) -> dict:
    """Origins without unknown entries (an origin is unknown when built
    outside user code)."""
    out = {}
    for key, value in origins.items():
        if key in ("filters", "checks"):
            if all(v is not None for v in value):
                out[key] = value
        elif key == "lets":
            out[key] = {k: v for k, v in value.items() if v is not None}
        elif value is not None:
            out[key] = value
    return out
