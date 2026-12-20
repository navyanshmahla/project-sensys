"""Exact literal values: numbers, durations and decisions."""

from __future__ import annotations

import re
from datetime import timedelta
from decimal import Decimal
from fractions import Fraction

from ._native import SensysError

ALLOW = "allow"
WARN = "warn"
REQUIRE_HUMAN_APPROVAL = "require_human_approval"
BLOCK = "block"
DECISIONS = (ALLOW, WARN, REQUIRE_HUMAN_APPROVAL, BLOCK)


class Percent:
    """`percent(50)` is the exact number 1/2, as `50%` in `.sensys`."""

    def __init__(self, value):
        self.value = exact(value) / 100


def percent(value) -> Percent:
    return Percent(value)


class Duration:
    """A duration in exact nanoseconds."""

    def __init__(self, nanoseconds: int):
        self.nanoseconds = nanoseconds


_UNITS = {
    "ns": 1,
    "us": 1_000,
    "ms": 1_000_000,
    "s": 1_000_000_000,
    "m": 60_000_000_000,
    "h": 3_600_000_000_000,
    "d": 86_400_000_000_000,
}


def duration(value: str | timedelta | Duration) -> Duration:
    """`"15m"`, `"1.5s"` or a `timedelta`, in whole nanoseconds."""
    if isinstance(value, Duration):
        return value
    if isinstance(value, timedelta):
        ns = (value.days * 86_400 + value.seconds) * 1_000_000_000 + value.microseconds * 1_000
        return Duration(ns)
    if isinstance(value, str):
        match = re.fullmatch(r"(\d+(?:\.\d+)?)(ns|us|ms|s|m|h|d)", value)
        if match:
            ns = Fraction(match.group(1)) * _UNITS[match.group(2)]
            if ns.denominator != 1:
                raise SensysError(f"duration `{value}` is not a whole number of nanoseconds")
            return Duration(int(ns))
    raise SensysError(f"invalid duration {value!r}; write e.g. '15m', '1.5s' or a timedelta")


def exact(value) -> Fraction:
    """An exact number. A float is read from its shortest text (0.1 is 1/10)."""
    if isinstance(value, bool):
        raise SensysError("a boolean is not a number")
    if isinstance(value, Percent):
        return value.value
    if isinstance(value, (int, Fraction)):
        return Fraction(value)
    if isinstance(value, float):
        if value != value or value in (float("inf"), float("-inf")):
            raise SensysError(f"{value} is not an exact number")
        return Fraction(Decimal(repr(value)))
    if isinstance(value, Decimal):
        return Fraction(value)
    if isinstance(value, str):
        return Fraction(value)
    raise SensysError(f"{value!r} is not a number")


def number_ir(value) -> dict:
    n = exact(value)
    return {"numerator": str(n.numerator), "denominator": str(n.denominator)}


def literal_ir(value) -> dict:
    """A Python constant as a core IR literal."""
    if value is None:
        return {"type": "null"}
    if isinstance(value, bool):
        return {"type": "boolean", "value": value}
    if isinstance(value, str):
        return {"type": "string", "value": value}
    if isinstance(value, (Duration, timedelta)):
        return {"type": "duration", "value": {"nanoseconds": str(duration(value).nanoseconds)}}
    return {"type": "number", "value": number_ir(value)}


def decision_ir(value: str) -> dict:
    if value not in DECISIONS:
        raise SensysError(f"{value!r} is not a decision; use ALLOW, WARN, REQUIRE_HUMAN_APPROVAL or BLOCK")
    return {"type": "string", "value": value}
