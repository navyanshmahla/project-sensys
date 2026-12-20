"""Policies on content: what a call carries, what a result holds, what is
in the context."""

from datetime import datetime, timezone

import pytest

import sensys as s

T0 = datetime(2026, 12, 1, tzinfo=timezone.utc)
KEY = r"sk-[A-Za-z0-9]{8,}"


def test_a_pattern_is_checked_against_an_argument_and_a_whole_record():
    p = s.Program("mail")
    send = p.tool("send_email", args={"to": s.String, "body": s.String, "cc": s.Array(s.String)})
    p.policy("no_key_in_body", on=send, require=~s.event.args.body.matches(KEY),
             on_pass=s.ALLOW, on_fail=s.BLOCK)
    p.policy("no_key_anywhere", on=send, require=~s.text(s.event.args).matches(KEY),
             on_pass=s.ALLOW, on_fail=s.BLOCK)
    compiled = p.compile()

    def decide(body, cc=()):
        event = s.tool_event("send_email", step=1, timestamp=T0, args={"to": "a@b.c", "body": body, "cc": list(cc)})
        return {r.id: r.outcome for r in compiled.evaluate(event).rules}

    assert decide("hello") == {"no_key_in_body": "pass", "no_key_anywhere": "pass"}
    assert decide("use sk-abcd1234EFGH") == {"no_key_in_body": "fail", "no_key_anywhere": "fail"}
    assert decide("hello", cc=["sk-abcd1234EFGH@x.y"]) == {"no_key_in_body": "pass", "no_key_anywhere": "fail"}


def test_a_bad_pattern_does_not_compile():
    p = s.Program("mail")
    send = p.tool("send_email", args={"body": s.String})
    p.policy("broken", on=send, require=s.event.args.body.matches("(unclosed"), on_pass=s.ALLOW, on_fail=s.BLOCK)
    with pytest.raises(s.SensysError, match="bad pattern"):
        p.compile()
    with pytest.raises(s.SensysError, match="a pattern is a string"):
        s.event.args.body.matches(s.event.args.body)
