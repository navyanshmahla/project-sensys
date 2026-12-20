"""Symbolic expressions. Building one records it; nothing is evaluated.

Python's `and`, `or`, `not` and chained comparisons cannot be overloaded, so
use `&`, `|`, `~` and separate comparisons. Using an expression as a Python
`bool` raises.
"""

from __future__ import annotations

import inspect
from datetime import timedelta
from decimal import Decimal
from fractions import Fraction

from ._native import SensysError
from ._origin import call_site
from .values import Duration, Percent, literal_ir

_BOOL_HINT = (
    "a SenSys expression has no Python truth value. Use `&`, `|` and `~` "
    "instead of `and`, `or` and `not`, write `a < b` and `b < c` as "
    "`(a < b) & (b < c)`, and `x.in_(xs)` instead of `x in xs`."
)


class Expr:
    """A core IR expression under construction."""

    def __init__(self):
        object.__setattr__(self, "_origin", call_site())

    def _ir(self, names: dict) -> dict:
        raise NotImplementedError

    def _queries(self):
        """Queries this expression reads, as (query, origin)."""
        return []

    # Python truth: always an error.
    def __bool__(self):
        raise SensysError(_BOOL_HINT)

    def __contains__(self, item):
        raise SensysError(_BOOL_HINT)

    def __iter__(self):
        raise SensysError("a SenSys expression cannot be iterated; use s.all / s.any / s.none")

    __hash__ = None

    # Comparisons.
    def __eq__(self, other):
        return Binary("eq", self, other)

    def __ne__(self, other):
        return Binary("neq", self, other)

    def __lt__(self, other):
        return Binary("lt", self, other)

    def __le__(self, other):
        return Binary("lte", self, other)

    def __gt__(self, other):
        return Binary("gt", self, other)

    def __ge__(self, other):
        return Binary("gte", self, other)

    # Arithmetic.
    def __add__(self, other):
        return Binary("add", self, other)

    def __radd__(self, other):
        return Binary("add", other, self)

    def __sub__(self, other):
        return Binary("subtract", self, other)

    def __rsub__(self, other):
        return Binary("subtract", other, self)

    def __mul__(self, other):
        return Binary("multiply", self, other)

    def __rmul__(self, other):
        return Binary("multiply", other, self)

    def __truediv__(self, other):
        return Binary("divide", self, other)

    def __rtruediv__(self, other):
        return Binary("divide", other, self)

    def __neg__(self):
        return Unary("negate", self)

    def __pos__(self):
        return Unary("positive", self)

    # Logic.
    def __and__(self, other):
        return Binary("and", self, other)

    def __rand__(self, other):
        return Binary("and", other, self)

    def __or__(self, other):
        return Binary("or", self, other)

    def __ror__(self, other):
        return Binary("or", other, self)

    def __invert__(self):
        return Unary("not", self)

    # Named operators.
    def exists(self) -> "Expr":
        return Unary("exists", self)

    def not_exists(self) -> "Expr":
        return Unary("not_exists", self)

    def in_(self, collection) -> "Expr":
        return Binary("in", self, collection)

    def not_in(self, collection) -> "Expr":
        return Binary("not_in", self, collection)

    def matches(self, pattern: str) -> "Expr":
        """Whether the regex `pattern` matches anywhere in this string.
        Patterns are the Rust `regex` dialect (no backreferences or
        lookaround) and are checked when the program compiles."""
        if not isinstance(pattern, str):
            raise SensysError("a pattern is a string")
        return Call("matches", [self, pattern])


def lift(value) -> Expr:
    """A Python value as an expression."""
    if isinstance(value, Expr):
        return value
    if value is None or isinstance(value, (bool, str, int, float, Decimal, Fraction, Percent, Duration, timedelta)):
        return Literal(value)
    if isinstance(value, (list, tuple)):
        return Array([lift(v) for v in value])
    if isinstance(value, dict):
        return Record({k: lift(v) for k, v in value.items()})
    raise SensysError(f"{value!r} cannot be used in a policy expression")


class Literal(Expr):
    def __init__(self, value):
        super().__init__()
        self.value = value
        literal_ir(value)  # fail early on bad values

    def _ir(self, names):
        return {"kind": "literal", "value": literal_ir(self.value)}


class Path(Expr):
    """`event.args.amount`, `env.limit`, a row alias, a let or a variable.
    Attribute access extends the path; `path["name"]` reads a field whose
    name clashes with a method."""

    def __init__(self, root: dict, segments=(), query=None):
        super().__init__()
        object.__setattr__(self, "_root", root)
        object.__setattr__(self, "_segments", tuple(segments))
        object.__setattr__(self, "_query", query)

    def __getattr__(self, name):
        if name.startswith("_"):
            raise AttributeError(name)
        return Path(self._root, self._segments + (name,), self._query)

    def __getitem__(self, name):
        return Path(self._root, self._segments + (name,), self._query)

    def __setattr__(self, name, value):
        raise SensysError("expressions are immutable")

    def _ir(self, names):
        root = self._root
        if self._query is not None:
            root = {"root": "let", "name": _query_name(self._query, names)}
        return {"kind": "path", "root": root, "segments": list(self._segments)}

    def _queries(self):
        return [(self._query, self._origin)] if self._query is not None else []


def _query_name(query, names: dict) -> str:
    name = names.get(id(query))
    if name is None:
        raise SensysError(
            "this query is used but not named; add it to the policy's `lets`"
            + _where(query._origin)
        )
    return name


def _where(origin) -> str:
    return f" ({origin['file']}:{origin['line']}: {origin['text']})" if origin else ""


class Unary(Expr):
    def __init__(self, op, expr):
        super().__init__()
        self.op, self.expr = op, lift(expr)

    def _ir(self, names):
        return {"kind": "unary", "op": self.op, "expr": self.expr._ir(names)}

    def _queries(self):
        return self.expr._queries()


class Binary(Expr):
    def __init__(self, op, left, right):
        super().__init__()
        self.op, self.left, self.right = op, lift(left), lift(right)

    def _ir(self, names):
        return {"kind": "binary", "op": self.op, "left": self.left._ir(names), "right": self.right._ir(names)}

    def _queries(self):
        return self.left._queries() + self.right._queries()


class Array(Expr):
    def __init__(self, items):
        super().__init__()
        self.items = [lift(i) for i in items]

    def _ir(self, names):
        return {"kind": "array", "items": [i._ir(names) for i in self.items]}

    def _queries(self):
        return [q for i in self.items for q in i._queries()]


class Record(Expr):
    def __init__(self, fields: dict):
        super().__init__()
        self.fields = {k: lift(v) for k, v in fields.items()}

    def _ir(self, names):
        return {"kind": "record", "fields": [{"name": k, "value": v._ir(names)} for k, v in self.fields.items()]}

    def _queries(self):
        return [q for v in self.fields.values() for q in v._queries()]


class Call(Expr):
    """A registered function, or an aggregate (`@count`, ...) in a query."""

    def __init__(self, function, args):
        super().__init__()
        self.function, self.args = function, [lift(a) for a in args]

    def _ir(self, names):
        return {"kind": "call", "function": self.function, "args": [a._ir(names) for a in self.args]}

    def _queries(self):
        return [q for a in self.args for q in a._queries()]


class Quantifier(Expr):
    def __init__(self, quantifier, collection, predicate):
        super().__init__()
        params = list(inspect.signature(predicate).parameters)
        if len(params) != 1:
            raise SensysError(f"{quantifier.upper()} takes a one-argument lambda, e.g. lambda t: t.total > 0")
        self.quantifier, self.variable = quantifier, params[0]
        self.collection = lift(collection)
        self.predicate = lift(predicate(Path({"root": "variable", "name": self.variable})))

    def _ir(self, names):
        return {
            "kind": "quantifier",
            "quantifier": self.quantifier,
            "variable": self.variable,
            "collection": self.collection._ir(names),
            "predicate": self.predicate._ir(names),
        }

    def _queries(self):
        return self.collection._queries() + self.predicate._queries()


# The decided event and the environment.
event = Path({"root": "event"})
env = Path({"root": "environment"})


def record(**fields) -> Expr:
    """A record value: `s.record(customer=r.args.customer_id, total=s.sum(r.args.amount))`."""
    return Record(fields)


def array(*items) -> Expr:
    return Array(items)


def all(collection, predicate) -> Expr:  # noqa: A001 - mirrors ALL(...)
    """True when `predicate` holds for every item: `s.all(totals, lambda t: t.total <= 100)`."""
    return Quantifier("all", collection, predicate)


def any(collection, predicate) -> Expr:  # noqa: A001
    return Quantifier("any", collection, predicate)


def none(collection, predicate) -> Expr:
    return Quantifier("none", collection, predicate)


def count() -> Expr:
    return Call("@count", [])


def sum(value) -> Expr:  # noqa: A001
    return Call("@sum", [value])


def min(value) -> Expr:  # noqa: A001
    return Call("@min", [value])


def max(value) -> Expr:  # noqa: A001
    return Call("@max", [value])


def text(value) -> Expr:
    """A value as text: a string as it is, anything else as JSON with sorted
    keys, so a pattern can be matched against a whole record."""
    return Call("text", [value])


def call(function: str, *args) -> Expr:
    """A registered scalar function by name."""
    return Call(function, args)
