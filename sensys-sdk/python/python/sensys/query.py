"""Fluent queries over the event log, planned in Rust (`core_ir::draft`).

    tool.completed.as_("r")             a source: completed `tool` calls
      .join(other.completed.as_("v"), on=lambda r, v: ...)
      .where(lambda r, v: ...)          functions get one row per alias, in order
      .within("24h") | .within(steps=8) | .before(s.event.step)
      .group_by(...).having(...).order_by(..., desc=True)
      .latest() | .first() | .all(fn) | .distinct(fn)          rows
      .count() | .sum(fn) | .min(fn) | .max(fn) | .select(fn)  one value

A finished `Query` is used like a value (`payment.result.currency`,
`payment.exists()`), and `query.rows("x")` reads an array query's rows.
"""

from __future__ import annotations

import inspect
from dataclasses import dataclass, field, replace

from ._native import SensysError
from .expr import Call, Expr, Path, lift
from .values import duration


def _row(alias: str) -> Path:
    return Path({"root": "alias", "name": alias})


def _window(span=None, *, steps=None, anchor=None) -> dict:
    if anchor is not None:
        return {"window": "before", "anchor": lift(anchor)}
    if steps is not None:
        if span is not None:
            raise SensysError("give a duration or steps=, not both")
        if not isinstance(steps, int) or isinstance(steps, bool) or steps < 0:
            raise SensysError("steps must be a non-negative integer")
        return {"window": "within_steps", "steps": steps}
    if span is None:
        raise SensysError("within() needs a duration ('24h') or steps=")
    return {"window": "within_duration", "nanoseconds": str(duration(span).nanoseconds)}


def _window_ir(window: dict | None, names: dict) -> dict | None:
    if window is None:
        return None
    if window["window"] == "before":
        return {"window": "before", "anchor": window["anchor"]._ir(names)}
    return window


@dataclass(frozen=True, eq=False)
class Source:
    """Rows to query: a tool's completed or failed calls, or an earlier
    query's rows. `.as_(alias)` names its rows; `.within()`/`.before()` here
    scope only this source."""

    tool: str | None
    status: str | None
    alias: str
    query: "Query | None" = None
    window: dict | None = None
    # Events of any kind (every tool's results, messages), when set.
    kind: str | None = None

    def as_(self, alias: str) -> "Source":
        return replace(self, alias=alias)

    def within(self, span=None, *, steps=None) -> "Source":
        self._raw("within")
        return replace(self, window=_window(span, steps=steps))

    def before(self, anchor) -> "Source":
        self._raw("before")
        return replace(self, window=_window(anchor=anchor))

    def _raw(self, what):
        if self.query is not None:
            raise SensysError(f"{what}() applies to events, not to a query's rows")

    def _ir(self, names: dict) -> dict:
        if self.query is not None:
            from .expr import _query_name

            source = {"source": "let", "name": _query_name(self.query, names)}
        elif self.kind is not None:
            source = {"source": "events", "kind": self.kind}
        else:
            source = {"source": "tool", "tool": self.tool, "status": self.status}
        relation = {"source": source, "alias": self.alias}
        if self.window is not None:
            relation["window"] = _window_ir(self.window, names)
        return relation

    # A source starts a query.
    def _builder(self) -> "Builder":
        return Builder(self)

    def join(self, other, on) -> "Builder":
        return self._builder().join(other, on)

    def where(self, predicate) -> "Builder":
        return self._builder().where(predicate)

    def group_by(self, keys) -> "Builder":
        return self._builder().group_by(keys)

    def order_by(self, key, desc=False) -> "Builder":
        return self._builder().order_by(key, desc)

    def latest(self, value=None) -> "Query":
        return self._builder().latest(value)

    def first(self, value=None) -> "Query":
        return self._builder().first(value)

    def all(self, value=None) -> "Query":
        return self._builder().all(value)

    def distinct(self, value=None) -> "Query":
        return self._builder().distinct(value)

    def count(self) -> "Query":
        return self._builder().count()

    def sum(self, value) -> "Query":
        return self._builder().sum(value)

    def min(self, value) -> "Query":
        return self._builder().min(value)

    def max(self, value) -> "Query":
        return self._builder().max(value)

    def select(self, value) -> "Query":
        return self._builder().select(value)


@dataclass(frozen=True, eq=False)
class Builder:
    """A query being built. Every step returns a new builder."""

    source: Source
    joins: tuple = ()
    filters: tuple = ()
    window: dict | None = None
    groups: tuple = ()
    having_: Expr | None = None
    order: tuple = field(default=())

    def _rows(self):
        return [_row(self.source.alias)] + [_row(s.alias) for s, _ in self.joins]

    def _apply(self, fn):
        """`fn` called with one row per alias; a plain expression as is."""
        if not callable(fn) or isinstance(fn, Expr):
            return lift(fn)
        rows = self._rows()
        params = inspect.signature(fn).parameters
        if len(params) != len(rows):
            raise SensysError(
                f"the function takes {len(params)} argument(s), but the query has {len(rows)} row alias(es): "
                + ", ".join(r._root["name"] for r in rows)
            )
        return lift(fn(*rows))

    def join(self, other: Source, on) -> "Builder":
        if not isinstance(other, Source):
            raise SensysError("join() takes a source, e.g. tool.completed.as_('v')")
        joined = replace(self, joins=self.joins + ((other, None),))
        return replace(joined, joins=self.joins + ((other, joined._apply(on)),))

    def where(self, predicate) -> "Builder":
        return replace(self, filters=self.filters + (self._apply(predicate),))

    def within(self, span=None, *, steps=None) -> "Builder":
        return replace(self, window=_window(span, steps=steps))

    def before(self, anchor) -> "Builder":
        return replace(self, window=_window(anchor=anchor))

    def group_by(self, keys) -> "Builder":
        value = keys if not callable(keys) or isinstance(keys, Expr) else None
        if value is None:
            rows = self._rows()
            value = keys(*rows)
        keys = value if isinstance(value, (tuple, list)) else (value,)
        return replace(self, groups=self.groups + tuple(lift(k) for k in keys))

    def having(self, predicate) -> "Builder":
        return replace(self, having_=self._apply(predicate))

    def order_by(self, key, desc=False) -> "Builder":
        return replace(self, order=self.order + ((self._apply(key), "desc" if desc else "asc"),))

    # Terminals.
    def _rows_value(self, value):
        if value is not None:
            return self._apply(value)
        if self.joins:
            raise SensysError("with joins, pass a function choosing the value, e.g. lambda r, v: s.record(...)")
        return _row(self.source.alias)

    def latest(self, value=None) -> "Query":
        return Query("latest", self._rows_value(value), self)

    def first(self, value=None) -> "Query":
        return Query("first", self._rows_value(value), self)

    def all(self, value=None) -> "Query":
        return Query("all", self._rows_value(value), self)

    def distinct(self, value=None) -> "Query":
        return Query("distinct", self._rows_value(value), self)

    def count(self) -> "Query":
        return Query("scalar", Call("@count", []), self)

    def sum(self, value) -> "Query":
        return Query("scalar", Call("@sum", [self._apply(value)]), self)

    def min(self, value) -> "Query":
        return Query("scalar", Call("@min", [self._apply(value)]), self)

    def max(self, value) -> "Query":
        return Query("scalar", Call("@max", [self._apply(value)]), self)

    def select(self, value) -> "Query":
        """One value built from aggregates, e.g. `lambda r: s.record(total=s.sum(r.args.amount), n=s.count())`."""
        return Query("scalar", self._apply(value), self)


class Query(Path):
    """A finished query. Name it in a policy's `lets`; use it as a value."""

    def __init__(self, mode: str, value: Expr, builder: Builder):
        super().__init__({"root": "let"})
        object.__setattr__(self, "_query", self)
        object.__setattr__(self, "_mode", mode)
        object.__setattr__(self, "_value", value)
        object.__setattr__(self, "_builder", builder)

    def rows(self, alias: str) -> Source:
        """This query's rows as a source (for an array query)."""
        return Source(None, None, alias, query=self)

    def _query_ir(self, names: dict) -> dict:
        b = self._builder
        out = {"mode": self._mode, "value": self._value._ir(names), "from": b.source._ir(names)}
        if b.joins:
            out["joins"] = [{"relation": s._ir(names), "on": on._ir(names)} for s, on in b.joins]
        if b.filters:
            out["filters"] = [f._ir(names) for f in b.filters]
        if b.window is not None:
            out["window"] = _window_ir(b.window, names)
        if b.groups:
            out["group_by"] = [g._ir(names) for g in b.groups]
        if b.having_ is not None:
            out["having"] = b.having_._ir(names)
        if b.order:
            out["order_by"] = [{"expr": e._ir(names), "direction": d} for e, d in b.order]
        return out
