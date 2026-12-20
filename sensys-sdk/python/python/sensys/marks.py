"""Marks: named yes/no facts about a piece of content, and where to look
for them.

    secret    = p.mark("secret", regex=r"sk-[A-Za-z0-9]{20,}")    # checked by the engine
    untrusted = p.mark("untrusted", tools=[fetch])                 # everything these tools return
    pricing   = p.mark("pricing", ask="Does this contain internal pricing?", min_score=0.9)

    s.event.has(secret)        the event being decided: a call's arguments,
                               a returned result, or a message's text
    s.context.has(untrusted)   something in the model's context right now
    s.session.has(pricing)     something the model has seen this session

A mark given several sources holds when any of them does.

`ask` is a question for a model. `Program.decision_model(system=...)` sets
the system prompt that model gets for every question, and `system=` on a
mark sets it for that one.

The engine never runs a model: whoever hosts
the model writes each answer on the event it is about
(`Compiled.judgments` lists where), and a policy that reads an answer that
is not there comes out MISSING, which blocks unless the policy says
otherwise.

`s.context` needs the event to say what is in the context (`context=[ids]`
on the event). `s.session` is everything the session's history holds,
except results that were withheld.
"""

from __future__ import annotations

from ._native import SensysError
from .expr import Binary, Call, Expr, Path, Unary, event, lift
from .values import exact

# The part of an event a mark is about, by event kind.
CONTENT = {"tool_proposed": "args", "tool_completed": "result", "message": "text"}
# The field that identifies an item, by event kind.
ID = {"tool_completed": "tool_call_id", "message": "id"}


class Mark:
    """A named fact about content. Make one with `Program.mark`."""

    def __init__(self, program, name, tools, regex, ask, min_score, origin, system=None):
        self.name, self._program, self._origin, self._system = name, program, origin, system
        self._tools, self._regex, self._ask, self._min_score = tools, regex, ask, min_score

    def _on(self, row: Path, kind: str) -> Expr | None:
        """Whether an event of `kind` (as `row`) has the mark; `None` when
        no source of the mark says anything about that kind."""
        parts = []
        if self._tools and kind.startswith("tool_"):
            names = list(self._tools)
            parts.append(row.tool == names[0] if len(names) == 1 else row.tool.in_(names))
        content = CONTENT.get(kind)
        if self._regex is not None and content is not None:
            text = row[content] if kind == "message" else Call("text", [row[content]])
            parts.append(text.matches(self._regex))
        if self._ask is not None and content is not None:
            judged = row.judgments[self.name]
            said = judged.answer == True  # noqa: E712 - builds an expression
            if self._min_score is not None:
                said = said & (judged.score >= self._min_score)
            parts.append(said)
        if not parts:
            return None
        whole = parts[0]
        for part in parts[1:]:
            whole = whole | part
        return whole

    def __repr__(self):
        return f"Mark({self.name!r})"


class EventHas(Expr):
    """`s.event.has(mark)`."""

    def __init__(self, mark: Mark):
        super().__init__()
        self.mark = mark

    def _ir(self, names):
        kind = getattr(names, "kind", None)
        on = self.mark._on(event, kind) if kind else None
        if on is None:
            raise SensysError(f"mark `{self.mark.name}` says nothing about the event this policy decides")
        return on._ir(names)

    def _text(self, names):
        return f"event has {self.mark.name}"


class Has(Expr):
    """`s.context.has(mark)` / `s.session.has(mark)`: one query per kind of
    item, named after the mark so a decision's reason can say what it found."""

    def __init__(self, view: str, mark: Mark):
        super().__init__()
        self.view, self.mark = view, mark
        self._built = {}

    def _parts(self):
        from .query import Source, _row

        kinds = ["tool_completed"] + (["message"] if self.mark._program._messages else [])
        queries = []
        for kind in kinds:
            if kind not in self._built:
                row = _row("item")
                held = self.mark._on(row, kind)
                if held is None:
                    self._built[kind] = None
                    continue
                if self.view == "context":
                    # The id test comes first: it is what a runtime looks rows up by.
                    held = row[ID[kind]].in_(event.context) & held
                elif kind == "tool_completed":
                    held = Unary("not", row.withheld) & held
                query = Source(None, None, "item", kind=kind).where(held).latest(row[ID[kind]])
                suffix = "_messages" if kind == "message" else ""
                object.__setattr__(query, "_auto_name", f"{self.mark.name}_in_{self.view}{suffix}")
                self._built[kind] = query
            if self._built[kind] is not None:
                queries.append(self._built[kind])
        if not queries:
            raise SensysError(f"mark `{self.mark.name}` says nothing about what a {self.view} holds")
        return queries

    def _whole(self) -> Expr:
        found = [Unary("exists", q) for q in self._parts()]
        whole = found[0]
        for more in found[1:]:
            whole = Binary("or", whole, more)
        return whole

    def _ir(self, names):
        return self._whole()._ir(names)

    def _text(self, names):
        return f"{self.view} has {self.mark.name}"

    def _queries(self):
        return [(q, self._origin) for q in self._parts()]


class View:
    """Where to look for a mark: `s.context` or `s.session`."""

    def __init__(self, name: str):
        self._name = name

    def has(self, mark: Mark) -> Expr:
        if not isinstance(mark, Mark):
            raise SensysError("has() takes a mark declared with Program.mark()")
        return Has(self._name, mark)

    def __repr__(self):
        return f"s.{self._name}"


context = View("context")
session = View("session")


def score(value):
    """A `min_score` as an exact number between 0 and 1."""
    n = exact(value)
    if not 0 <= n <= 1:
        raise SensysError("min_score is between 0 and 1")
    return n


__all__ = ["Mark", "View", "context", "session", "lift"]
