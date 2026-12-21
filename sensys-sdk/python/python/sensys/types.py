"""Field types for tools and the environment, as core IR schemas."""

from __future__ import annotations

from ._native import SensysError


class Type:
    """A field type. `.optional()` and `.default(value)` return new types."""

    def __init__(self, ir: dict, optional: bool = False, default=None, has_default: bool = False):
        self._ir = ir
        self._optional = optional
        self._default = default
        self._has_default = has_default

    def optional(self) -> "Type":
        return Type(self._ir, True, self._default, self._has_default)

    def default(self, value) -> "Type":
        return Type(self._ir, self._optional, value, True)

    def type_ir(self) -> dict:
        return self._ir

    def field_ir(self, name: str) -> dict:
        from .expr import lift

        ty = {"type": "optional", "inner": self._ir} if self._optional else self._ir
        field = {"name": name, "type": ty, "optional": self._optional}
        if self._has_default:
            field["default"] = lift(self._default)._ir({})
        return field

    def __repr__(self):
        return f"Type({self._ir})"


String = Type({"type": "string"})
Number = Type({"type": "number"})
Boolean = Type({"type": "boolean"})
Timestamp = Type({"type": "timestamp"})
Duration = Type({"type": "duration"})
Null = Type({"type": "null"})
Any = Type({"type": "any"})


def Array(items: Type) -> Type:
    return Type({"type": "array", "items": _type(items).type_ir()})


def Object(**fields: Type) -> Type:
    return Type({"type": "object", "fields": fields_ir(fields)})


def Optional(inner: Type) -> Type:
    return _type(inner).optional()


def _type(t) -> Type:
    if not isinstance(t, Type):
        raise SensysError(f"{t!r} is not a type; use String, Number, Array(String), ...")
    return t


def fields_ir(fields: dict) -> list:
    return [_type(t).field_ir(name) for name, t in fields.items()]
