"""SenSys: write tool-call policies in Python and compile them to core IR.

    import sensys as s

    p = s.Program("refunds")
    pay = p.tool("pay", args={"amount": s.Number})
    paid = pay.completed.as_("p").within("24h").sum(lambda p: p.args.amount)
    p.policy("cap", on=pay, lets={"paid": paid},
             require=paid + s.event.args.amount <= 1000,
             on_pass=s.ALLOW, on_fail=s.BLOCK)
    compiled = p.compile()

Expressions are built, never run: use `&`, `|`, `~` for and/or/not.
"""

from ._native import SensysError
from .compiled import (
    MISSING,
    Compiled,
    Decision,
    OutputExplanation,
    Report,
    RuleResult,
    Runtime,
    Session,
    TraceReport,
    Warning,
    load,
    message_event,
    tool_event,
)
from .expr import Expr, all, any, array, call, count, env, event, max, min, none, record, sum, text
from .guard import DecisionModel, Guard, GuardSession, Verdict, journal_head, replay_journal, verify_journal
from .marks import Mark, context, session
from .wrap import wrap, wrap_create
from .program import Messages, Program, Target, Tool
from .query import Builder, Query, Source
from .types import Any, Array, Boolean, Duration, Null, Number, Object, Optional, String, Timestamp, Type
from .values import ALLOW, BLOCK, REQUIRE_HUMAN_APPROVAL, WARN, duration, percent

__all__ = [
    "ALLOW", "BLOCK", "MISSING", "REQUIRE_HUMAN_APPROVAL", "WARN",
    "Any", "Array", "DecisionModel", "Guard", "GuardSession", "Verdict", "journal_head", "replay_journal",
    "verify_journal", "wrap", "wrap_create", "Mark", "Messages", "Target", "context", "message_event", "session", "Boolean", "Builder", "Compiled", "Decision", "Duration", "Expr", "Null", "Number",
    "Object", "Optional", "OutputExplanation", "Program", "Query", "Report", "RuleResult", "Runtime", "Session", "SensysError", "Source", "String",
    "Timestamp", "Tool", "TraceReport", "Type", "Warning",
    "all", "any", "array", "call", "count", "duration", "env", "event", "load", "max", "min", "none",
    "percent", "record", "sum", "text", "tool_event",
]
