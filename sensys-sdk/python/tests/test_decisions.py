"""Decisions from Python programs match their `.sensys` twins and the
expected outcomes."""

from dataclasses import replace
from datetime import datetime, timezone
from decimal import Decimal

import pytest

import sensys as s

from examples import docs_refunds
from test_same_as_sensys import docs_loaded

T0 = datetime(2026, 12, 1, tzinfo=timezone.utc)


def at(step):
    """Each step one second after T0, as a datetime."""
    return T0.replace(second=step)


def verify(step, case="c1", customer="u1"):
    return s.tool_event(
        "verify_refund_candidate", status="completed", step=step, timestamp=at(step),
        args={"case_id": case, "customer_id": customer},
        result={"eligible": True, "verification_id": f"v{step}"},
    )


def approve(step, case="c1"):
    return s.tool_event(
        "approve_refund", status="completed", step=step, timestamp=at(step), agent_id="compliance_agent",
        args={"case_id": case}, result={"approved": True, "approval_id": f"a{step}"},
    )


def refund(step, amount, case="c1", approval=None, completed=False, verification="v1"):
    args = {"case_id": case, "customer_id": "u1", "amount": amount, "verification_id": verification}
    if approval is not None:
        args["approval_id"] = approval
    if completed:
        return s.tool_event("send_refund", status="completed", step=step, timestamp=at(step), args=args,
                            result={"refund_id": f"r{step}"})
    return s.tool_event("send_refund", step=step, timestamp=at(step), args=args)


ENV = {"blocked_customers": ["u9"]}

# name: (event, history, env, decision, {rule: outcome})
SCENARIOS = {
    "verified small refund": (refund(2, 100), [verify(1)], ENV, "allow",
                              {"refund_requires_verification": "pass", "high_value_refund_requires_compliance": "not_applicable"}),
    "the latest verification counts": (refund(3, 100, verification="v2"), [verify(1), verify(2)], ENV, "allow",
                                       {"refund_requires_verification": "pass"}),
    "an older verification does not": (refund(3, 100, verification="v1"), [verify(1), verify(2)], ENV, "block",
                                       {"refund_requires_verification": "fail"}),
    "no verification": (refund(1, 100), [], ENV, "block", {"refund_requires_verification": "fail"}),
    "high value, approval id missing": (refund(3, 600), [verify(1), approve(2)], ENV, "require_human_approval",
                                        {"high_value_refund_requires_compliance": "missing"}),
    "high value, approved": (refund(3, Decimal("600.5"), approval="a2"), [verify(1), approve(2)], ENV, "allow",
                             {"high_value_refund_requires_compliance": "pass"}),
    "duplicate": (refund(3, 10), [verify(1), refund(2, 10, completed=True)], ENV, "block",
                  {"prevent_duplicate_refund": "fail", "refund_cooldown": "fail"}),
    "over the daily cap": (refund(4, 300.5, case="c2"), [verify(1, case="c2"), refund(2, 700, case="c3", completed=True)],
                           ENV, "block", {"daily_refund_cap": "fail"}),
    "exactly the daily cap": (refund(4, 300, case="c2"), [verify(1, case="c2"), refund(2, 700, case="c3", completed=True)],
                              ENV, "warn", {"daily_refund_cap": "pass", "refund_cooldown": "fail"}),
    "blocked customer": (refund(2, 10), [verify(1)], {"blocked_customers": ["u1"]}, "block",
                         {"refund_rate_and_failure_breaker": "fail"}),
}


def unworded(decision):
    """A decision without the wording of its reasons: each front end quotes
    a failed check as its own source wrote it."""
    explanation = {
        name: replace(o, message="", reasons=[{k: v for k, v in r.items() if k != "check"} for r in o.reasons])
        for name, o in decision.explanation.items()
    }
    return replace(decision, explanation=explanation)


@pytest.fixture(scope="module")
def programs():
    return docs_refunds.program().compile(), docs_loaded()


@pytest.mark.parametrize("name", SCENARIOS)
def test_same_decisions_as_sensys(programs, name):
    python, sensys = programs
    event, history, env, decision, outcomes = SCENARIOS[name]
    got = python.evaluate(event, history, env)
    assert unworded(got) == unworded(sensys.evaluate(event, history, env))
    assert got.decision == decision
    by_rule = {r.id: r.outcome for r in got.rules}
    for rule, outcome in outcomes.items():
        assert by_rule[rule] == outcome, (rule, got.rules)


def test_errors_and_exact_numbers():
    p = s.Program("math")
    pay = p.tool("pay", args={"amount": s.Number, "parts": s.Number})
    p.policy("split", on=pay, require=s.event.args.amount / s.event.args.parts <= s.percent(10),
             on_pass=s.ALLOW, on_fail=s.WARN, on_error=s.BLOCK)
    compiled = p.compile()

    def decide(amount, parts):
        return compiled.evaluate(s.tool_event("pay", step=1, timestamp=1, args={"amount": amount, "parts": parts}))

    assert decide(1, 10).decision == "allow"  # exactly 10%
    assert decide(0.1, 1).decision == "allow"  # 0.1 is exact
    assert decide(0.30000000000000004, 3).decision == "warn"
    error = decide(1, 0)
    assert (error.decision, error.rules[0].outcome) == ("block", "error")
    assert set(error.rules[0].fault) == {"error"}


def test_bad_events_are_malformed_and_bad_history_is_rejected():
    compiled = docs_refunds.program().compile()
    # A bad event is decided: the malformed decision (BLOCK), and no rule ran.
    bad = compiled.evaluate(refund(1, "lots"), [], ENV)
    assert bad.decision == "block"
    assert bad.malformed[0]["reason"] == "schema" and "amount" in bad.malformed[0]["message"]
    assert {r.outcome for r in bad.rules} == {"error"}
    unknown = compiled.evaluate(s.tool_event("nope", step=1, timestamp=1), [], ENV)
    assert [m["reason"] for m in unknown.malformed] == ["unknown_variant"]
    stale = compiled.evaluate(refund(1, 10), [verify(1)], ENV)
    assert [m["reason"] for m in stale.malformed] == ["step_not_increasing"]
    # A history that could never have been recorded is the caller's bug.
    with pytest.raises(s.SensysError, match=r"history\[1\]: step 1"):
        compiled.evaluate(refund(5, 10), [verify(1), verify(1)], ENV)


def test_decisions_are_explained(programs):
    python, _ = programs
    event, history, env, _, _ = SCENARIOS["duplicate"]
    decision = python.evaluate(event, history, env)
    explained = decision.explanation["decision"]
    assert explained.value == "block"
    assert explained.deciding == ["prevent_duplicate_refund"]
    assert "refund_cooldown" in explained.overridden  # it only warned
    assert explained.conflict and not explained.defaulted
    assert decision.malformed == []
    # The docs program lists its agents, and these events name none.
    assert decision.notes == [{"note": "unknown_agent", "agent_id": None}]
