"""Warnings name Python lines; mistakes fail at build time, at the user's line."""

import json

import pytest

import sensys as s

SENSYS = """SENSYS 1
TOOL pay { ARGS { amount: number } RESULT {} }
POLICY never { WHEN pay.PROPOSED WHERE event.args.amount > 10 AND event.args.amount < 5
  REQUIRE event.args.amount > 0 ON PASS ALLOW ON FAIL BLOCK }
POLICY cap { WHEN pay.PROPOSED REQUIRE event.args.amount <= 100 ON PASS ALLOW ON FAIL BLOCK }
POLICY tighter { WHEN pay.PROPOSED REQUIRE event.args.amount <= 50 ON PASS ALLOW ON FAIL BLOCK }
"""


def python_twin():
    p = s.Program("default")
    pay = p.tool("pay", args={"amount": s.Number})
    amount = s.event.args.amount
    p.policy("never", on=pay, where=(amount > 10) & (amount < 5), require=amount > 0,
             on_pass=s.ALLOW, on_fail=s.BLOCK)
    p.policy("cap", on=pay, require=amount <= 100, on_pass=s.ALLOW, on_fail=s.BLOCK)
    p.policy("tighter", on=pay, require=amount <= 50, on_pass=s.ALLOW, on_fail=s.BLOCK)
    return p


def test_warnings_match_sensys_and_point_at_python():
    python = python_twin().compile().check()
    sensys = s.load(SENSYS).check()
    summary = lambda report: sorted((w.kind, tuple(w.policies), w.primary) for w in report.warnings)  # noqa: E731
    assert summary(python) == summary(sensys)
    assert len(python) >= 2, python.text
    sources = [src for w in python.warnings for src in w.sources]
    assert sources and all(src["file"] == __file__ for src in sources), sources
    assert __file__ in python.text


def test_python_logic_operators_are_refused():
    amount = s.event.args.amount
    with pytest.raises(s.SensysError, match="instead of `and`"):
        (amount > 1) and (amount < 5)
    with pytest.raises(s.SensysError, match="no Python truth value"):
        1 < amount < 5
    with pytest.raises(s.SensysError):
        amount in [1, 2]


def test_unnamed_query_is_an_error():
    p = s.Program("p")
    pay = p.tool("pay", args={"amount": s.Number})
    paid = pay.completed.sum(lambda r: r.args.amount)
    with pytest.raises(s.SensysError, match="not named"):
        p.policy("cap", on=pay, require=paid < 10, on_pass=s.ALLOW, on_fail=s.BLOCK)


def planner_error(build):
    p = s.Program("p")
    pay = p.tool("pay", args={"amount": s.Number})
    query = build(pay)
    line = query._origin["line"]
    p.policy("q", on=pay, lets={"n": query}, require=query.exists(), on_pass=s.ALLOW, on_fail=s.BLOCK)
    with pytest.raises(s.SensysError) as caught:
        p.compile()
    error = caught.value.errors[0]
    assert (error["file"], error["line"], error["query"]) == (__file__, line, "n")
    assert f"{__file__}:{line}" in str(caught.value)
    return error["message"]


def test_query_shape_errors_point_at_the_query():
    assert "aggregate used outside" in planner_error(lambda pay: pay.completed.where(lambda r: s.count() > 1).all())
    assert "LATEST" in planner_error(lambda pay: pay.completed.order_by(lambda r: r.args.amount).latest())


def test_lambda_arity_is_checked():
    p = s.Program("p")
    a = p.tool("a")
    b = p.tool("b")
    with pytest.raises(s.SensysError, match="2 row alias"):
        a.completed.join(b.completed, on=lambda a: a.step == 1)


def test_bad_values_and_decisions():
    with pytest.raises(s.SensysError, match="nanoseconds"):
        s.duration("1.5ns")
    with pytest.raises(s.SensysError, match="not a decision"):
        p = s.Program("p")
        pay = p.tool("pay")
        p.policy("x", on=pay, require=True, on_pass="ok", on_fail=s.BLOCK)
    with pytest.raises(s.SensysError, match="exact number"):
        s.event.args.x < float("nan")


def test_registry_lists_builtin_extensions():
    from sensys import _native

    names = {a["name"] for a in json.loads(_native.registry())["aggregates"]}
    assert names == {"count", "sum", "min", "max"}
