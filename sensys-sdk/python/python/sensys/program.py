"""Programs: tools, environment, agents, runtime settings and policies,
built into a draft program and finished by the engine."""

from __future__ import annotations

import json

from ._native import SensysError
from . import _native
from ._origin import call_site
from .compiled import Compiled, native
from .expr import Expr, env, lift
from .query import Query, Source
from .types import fields_ir
from .values import BLOCK, decision_ir, duration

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

    def _ir(self) -> dict:
        return {"name": self.name, "args": fields_ir(self._args), "result": fields_ir(self._result)}

    def __repr__(self):
        return f"Tool({self.name!r})"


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
        }
        self._rules: list[dict] = []

    def tool(self, name: str, args: dict | None = None, result: dict | None = None) -> Tool:
        if any(t.name == name for t in self._tools):
            raise SensysError(f"tool `{name}` declared twice")
        tool = Tool(name, dict(args or {}), dict(result or {}), call_site())
        self._tools.append(tool)
        return tool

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
    ) -> None:
        """Defaults, as the `.sensys` RUNTIME block. Unset values stay BLOCK."""
        for key, value in [
            ("unmatched_tool", unmatched_tool),
            ("malformed_event", malformed_event),
            ("missing_value", missing_value),
            ("evaluation_error", evaluation_error),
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
        on: Tool,
        require=(),
        where=(),
        lets: dict | None = None,
        on_pass: str,
        on_fail: str,
        on_missing: str | None = None,
        on_error: str | None = None,
        description: str = "",
    ) -> None:
        """A policy on proposed calls of `on`: when every `where` holds, every
        `require` must hold. `lets` names the queries it reads, in order."""
        origin = call_site()
        if not isinstance(on, Tool) or on not in self._tools:
            raise SensysError(f"policy `{id}`: `on` must be a tool declared on this program")
        if any(r["id"] == id for r in self._rules):
            raise SensysError(f"policy `{id}` declared twice")
        filters = [lift(e) for e in _list(where)]
        checks = [lift(e) for e in _list(require)]
        lets = dict(lets or {})
        names = {}
        for name, query in lets.items():
            if not isinstance(query, Query):
                raise SensysError(f"policy `{id}`: let `{name}` is not a query")
            names[_identity(query)] = name  # `id` is shadowed here
        queries = [{"name": name, "query": q._query_ir(names)} for name, q in lets.items()]
        rule = {
            "id": id,
            "description": description,
            "trigger": {
                "kind": "tool_proposed",
                "matching": [{"path": ["tool"], "value": {"type": "string", "value": on.name}}],
                "filters": [e._ir(names) for e in filters],
            },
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
                    "checks": [e._origin for e in checks],
                    "lets": {name: q._origin for name, q in lets.items()},
                    "pass": origin,
                    "fail": origin,
                }
            ),
        }
        self._rules.append(rule)

    def draft(self) -> dict:
        """The draft program the engine finishes (`core_ir::draft`)."""
        kinds = json.loads(native(_native.tool_event_kinds, json.dumps([t._ir() for t in self._tools])))
        for kind in kinds:
            for variant in kind["variants"]:
                origin = next(t._origin for t in self._tools if t.name == variant["key"])
                if origin:
                    variant["origin"] = origin
        runtime = {"malformed": {"decision": decision_ir(self._runtime["malformed_event"])}}
        if self._runtime["max_lateness"] is not None:
            runtime["max_lateness"] = self._runtime["max_lateness"]
        return {
            "version": CORE_IR_VERSION,
            "id": self.id,
            "label": self.version,
            "environment_id": self.environment_id,
            "event_kinds": kinds,
            "environment": fields_ir(self._env),
            "agents": self._agents,
            "outputs": [{"name": "decision", "kind": "decision", "default": decision_ir(self._runtime["unmatched_tool"])}],
            "rules": [self._finish_case(r) for r in self._rules],
            "runtime": runtime,
        }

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
