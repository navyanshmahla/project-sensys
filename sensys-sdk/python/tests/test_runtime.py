"""Sessions keep history, and traces replay to a report."""

import json

import pytest

import sensys as s


def program() -> s.Program:
    p = s.Program("pay")
    pay = p.tool("pay", args={"user": s.String, "amount": s.Number})
    env = p.env(limit=s.Number.default(100))
    spent = pay.completed.as_("p").where(lambda p: p.args.user == s.event.args.user).sum(lambda p: p.args.amount)
    p.policy("cap", on=pay, lets={"spent": spent}, require=spent + s.event.args.amount <= env.limit,
             on_pass=s.ALLOW, on_fail=s.BLOCK)
    p.policy("gate", on=pay, where=s.event.args.amount > 0, require=s.event.args.amount < env.limit,
             on_pass=s.ALLOW, on_fail=s.WARN)
    return p


def pay(step, amount, status="proposed", run=None):
    return s.tool_event("pay", status=status, step=step, timestamp=step, run_id=run,
                        args={"user": "u", "amount": amount})


def has_dbsp() -> bool:
    try:
        program().compile().runtime(backend="dbsp")
        return True
    except s.SensysError as error:
        assert "no dbsp backend" in str(error)
        return False


BACKENDS = ["reference", pytest.param("dbsp", marks=pytest.mark.skipif(not has_dbsp(), reason="built without dbsp"))]


def test_unknown_backends_are_refused():
    with pytest.raises(s.SensysError, match="unknown backend `fast`"):
        program().compile().runtime(backend="fast")


@pytest.mark.parametrize("backend", BACKENDS)
def test_a_session_remembers_what_was_appended(backend):
    compiled = program().compile()
    session = compiled.session("run-1", backend=backend)
    history = []
    for step, amount, status in [(1, 60, "proposed"), (2, 60, "completed"), (3, 50, "proposed"),
                                 (4, 30, "completed"), (5, 10, "proposed"), (6, 11, "proposed")]:
        event = pay(step, amount, status)
        if status == "proposed":
            decision = session.decide(event)
            assert decision == compiled.evaluate(event, history), event
        else:
            session.append(event)
            history.append(event)
    assert decision.decision == "block"  # 60 + 30 + 11 > 100
    assert decision.explanation["decision"].deciding == ["cap"]

    with pytest.raises(s.SensysError, match="step 4 does not come after step 4"):
        session.append(pay(4, 1, "completed"))
    with pytest.raises(s.SensysError, match="decided, not appended"):
        session.append(pay(9, 1))
    assert session.decide(pay(2, 1)).malformed[0]["reason"] == "step_not_increasing"

    # Other sessions of the same runtime are separate; closing forgets one.
    other = session.runtime.session("run-2")
    assert other.decide(pay(1, 100)).decision == "warn"
    session.close()
    assert session.decide(pay(1, 100)).decision == "warn"


def test_deployment_values_are_validated_and_checked():
    compiled = program().compile()
    assert len(compiled.runtime().warnings) == 0
    strict = compiled.runtime(env={"limit": 0})
    assert [w.kind for w in strict.warnings.warnings] == ["never_passes"]
    assert __file__ in str(strict.warnings)
    assert strict.session().decide(pay(1, 1)).decision == "block"
    with pytest.raises(s.SensysError, match="environment.limit"):
        compiled.runtime(env={"limit": "lots"})


def test_traces_replay_to_a_report(tmp_path):
    trace = tmp_path / "t.jsonl"
    events = [pay(1, 60, run="a"), pay(2, 60, "completed", run="a"), pay(1, 90, run="b"),
              pay(3, 50, run="a"), s.tool_event("wire", step=4, timestamp=4, run_id="a")]
    trace.write_text("\n".join(json.dumps(e) for e in events) + "\n")
    report = program().compile().eval_traces(trace)
    assert (report["events"], report["sessions"], report["decided"], report["malformed"]) == (5, 2, 3, 1)
    assert report["outputs"]["decision"] == {"allow": 2, "block": 2}
    cap = report["rules"][0]
    assert (cap["id"], cap["pass"], cap["fail"]) == ("cap", 2, 1)
    assert cap["examples"][0]["line"] == 4 and cap["examples"][0]["session"] == "a"
    assert "cap did not pass, first at:" in str(report)
    assert report["malformed_examples"][0]["reasons"][0]["message"] == "unknown tool `wire`"

    with pytest.raises(s.SensysError, match="failed to read"):
        program().compile().eval_traces(tmp_path / "missing.jsonl")
    trace.write_text("not json\n")
    with pytest.raises(s.SensysError, match=r"t\.jsonl:1: "):
        program().compile().eval_traces(trace)


@pytest.mark.skipif(not has_dbsp(), reason="built without dbsp")
def test_a_store_continues_from_its_last_checkpoint(tmp_path):
    compiled = program().compile()
    runtime = compiled.runtime(store=tmp_path / "state")
    runtime.append("run", pay(1, 60, "completed"))
    runtime.checkpoint()
    runtime.append("run", pay(2, 30, "completed"))  # after the checkpoint: lost
    assert runtime.decide("run", pay(3, 20)).decision == "block"
    del runtime

    runtime = compiled.runtime(store=tmp_path / "state")
    assert runtime.decide("run", pay(3, 20)).decision == "allow"
    assert runtime.decide("run", pay(1, 20)).malformed[0]["reason"] == "step_not_increasing"

    with pytest.raises(s.SensysError, match="no store to checkpoint to"):
        compiled.runtime().checkpoint()
    other = program()
    other.policy("more", on=other.tool("ping"), require=s.event.step > 0, on_pass=s.ALLOW, on_fail=s.BLOCK)
    del runtime
    with pytest.raises(s.SensysError, match="different program"):
        other.compile().runtime(store=tmp_path / "state")
