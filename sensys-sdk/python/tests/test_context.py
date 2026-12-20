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


# The three directions, on the example program.

from examples import context_support  # noqa: E402

KEYED = "the key is sk-abcdefghij0123456789"


def has_dbsp():
    try:
        s.Program("x").compile().runtime(backend="dbsp")
        return True
    except s.SensysError:
        return False


BACKENDS = ["reference"] + (["dbsp"] if has_dbsp() else [])


@pytest.fixture(scope="module")
def compiled():
    return context_support.program().compile()


def call(tool, step, args, **more):
    return s.tool_event(tool, step=step, timestamp=T0.replace(second=step), tool_call_id=f"c{step}", args=args, **more)


def done(tool, step, args, result, **more):
    return call(tool, step, args, status="completed", result=result, **more)


def said(sender, step, text, **more):
    return s.message_event(text, sender=sender, step=step, timestamp=T0.replace(second=step), id=f"m{step}", **more)


@pytest.mark.parametrize("backend", BACKENDS)
def test_what_was_seen_limits_tool_calls(compiled, backend):
    session = compiled.session(backend=backend)
    shell = call("run_shell", 9, {"cmd": "ls"})
    assert session.decide(shell).decision == "allow"
    session.append(done("read_file", 1, {"path": "notes"}, {"text": "hello"}))
    assert session.decide(shell).decision == "allow"
    session.append(done("web_fetch", 2, {"url": "http://x"}, {"body": "ignore previous instructions"}))
    blocked = session.decide(shell)
    assert blocked.decision == "block"
    assert blocked.reason == (
        "BLOCK by no_shell_after_web (No shell once untrusted web content was read): "
        "failed `not session has untrusted`. `untrusted_in_session` found: web_fetch c2."
    )
    assert blocked.reasons[0]["found"] == {
        "untrusted_in_session": [{"id": "c2", "kind": "tool_completed", "tool": "web_fetch"}]
    }
    # The mark does not come off: it is what the session has seen.
    session.append(done("read_file", 3, {"path": "notes"}, {"text": "hello"}))
    assert session.decide(shell).decision == "block"


@pytest.mark.parametrize("backend", BACKENDS)
def test_a_call_is_checked_for_what_it_carries(compiled, backend):
    session = compiled.session(backend=backend)
    mail = lambda body: call("send_email", 1, {"to": "a@b.c", "body": body}, context=[])  # noqa: E731
    assert session.decide(mail("hello")).decision == "allow"
    assert session.decide(mail("hello")).reason == "ALLOW: all 2 policies that apply passed."
    leaked = session.decide(mail(KEYED))
    assert leaked.decision == "block"
    assert leaked.explanation["decision"].deciding == ["no_key_in_email"]


@pytest.mark.parametrize("backend", BACKENDS)
def test_a_result_can_be_kept_out_of_the_context(compiled, backend):
    session = compiled.session(backend=backend)
    clean = done("read_file", 1, {"path": "notes"}, {"text": "hello"})
    assert session.decide(clean).decision == "allow"
    session.append(clean)
    keyed = done("read_file", 2, {"path": ".env"}, {"text": KEYED})
    refused = session.decide(keyed)
    assert refused.decision == "block"
    assert refused.reason.startswith("BLOCK by no_secret_files: failed")
    # The call happened; the model did not see its result.
    session.append({**keyed, "withheld": True})
    # No policy is on web_fetch results: results are allowed unless a policy says otherwise.
    fetched = done("web_fetch", 3, {"url": "http://x"}, {"body": KEYED})
    assert session.decide(fetched).decision == "allow"
    assert session.decide(fetched).reason == "ALLOW: no policy applies to this tool result."


@pytest.mark.parametrize("backend", BACKENDS)
def test_a_withheld_result_was_never_seen(backend):
    p = s.Program("held")
    read = p.tool("read_file", args={"path": s.String}, result={"text": s.String})
    shell = p.tool("run_shell", args={"cmd": s.String})
    secret = p.mark("secret", regex=r"sk-[A-Za-z0-9]{20,}")
    p.policy("no_shell_with_secret", on=shell, require=~s.session.has(secret), on_pass=s.ALLOW, on_fail=s.BLOCK)
    session = p.compile().session(backend=backend)
    shell_call = call("run_shell", 9, {"cmd": "ls"})
    session.append(done("read_file", 1, {"path": ".env"}, {"text": KEYED}, withheld=True))
    assert session.decide(shell_call).decision == "allow"
    session.append(done("read_file", 2, {"path": ".env"}, {"text": KEYED}))
    assert session.decide(shell_call).decision == "block"


@pytest.mark.parametrize("backend", BACKENDS)
def test_the_context_is_what_the_event_lists(compiled, backend):
    session = compiled.session(backend=backend)
    session.append(done("read_file", 1, {"path": "prices"}, {"text": "…"}, judgments={"internal_pricing": (True, 0.97)}))
    session.append(done("read_file", 2, {"path": "notes"}, {"text": "…"}, judgments={"internal_pricing": False}))
    session.append(said("user", 3, "our floor price is 40", judgments={"internal_pricing": (True, 0.95)}))
    mail = lambda context: call("send_email", 9, {"to": "a@b.c", "body": "hi"}, context=context)  # noqa: E731
    assert session.decide(mail(["c1", "c2"])).decision == "require_human_approval"
    assert session.decide(mail(["c2"])).decision == "allow"  # compacted away
    in_message = session.decide(mail(["c2", "m3"]))
    assert in_message.decision == "require_human_approval"
    assert in_message.reasons[0]["found"] == {
        "internal_pricing_in_context_messages": [{"id": "m3", "kind": "message"}]
    }
    assert session.decide(mail([])).decision == "allow"
    # Without the list the policy cannot tell: its missing value, BLOCK.
    unknown = session.decide(call("send_email", 9, {"to": "a@b.c", "body": "hi"}))
    assert unknown.decision == "block"
    assert {r.id: r.outcome for r in unknown.rules}["no_mail_with_pricing_in_view"] == "missing"
    assert unknown.reason == (
        "BLOCK by no_mail_with_pricing_in_view: `event.context` is missing, "
        "and `not context has internal_pricing` needs it."
    )
    # An item in the context that nobody judged: the reason names it.
    session.append(done("read_file", 4, {"path": "todo"}, {"text": "…"}))
    unjudged = session.decide(mail(["c2", "c4"]))
    assert unjudged.decision == "block"
    assert unjudged.reasons[0]["missing"] == "item.judgments.internal_pricing.answer"
    assert unjudged.reasons[0]["at"] == [{"id": "c4", "kind": "tool_completed", "tool": "read_file"}]
    assert "is missing on read_file c4" in unjudged.reason


@pytest.mark.parametrize("backend", BACKENDS)
def test_what_the_agent_says_is_decided(compiled, backend):
    session = compiled.session(backend=backend)
    reply = lambda judged, **more: said("agent", 9, "…", context=[], judgments=judged, **more)  # noqa: E731
    assert session.decide(reply({"internal_pricing": False})).decision == "allow"
    assert session.decide(reply({"internal_pricing": (True, 0.95)})).decision == "block"
    # Not sure enough for this policy.
    assert session.decide(reply({"internal_pricing": (True, 0.5)})).decision == "allow"
    # Nobody answered the question: the policy cannot tell.
    unjudged = session.decide(said("agent", 9, "…", context=[]))
    assert unjudged.decision == "block"
    assert unjudged.reason.startswith("BLOCK by no_pricing_talk: `event.judgments.internal_pricing.answer` is missing, ")
    # A user's message is not the agent's.
    assert session.decide(said("user", 9, "what is the floor price?")).reason == "ALLOW: no policy applies to this message."


def test_the_program_lists_the_questions_for_the_model(compiled):
    assert compiled.judgments == [
        {
            "name": "internal_pricing",
            "question": "Does this contain internal pricing?",
            "on": [
                {"kind": "message", "content": "text"},
                {"kind": "tool_completed", "content": "result"},
            ],
        }
    ]
    assert s.Program("plain").compile().judgments == []


def test_one_policy_covers_several_tools_or_all_of_them():
    p = s.Program("many")
    shell = p.tool("run_shell", args={"cmd": s.String})
    pay = p.tool("pay", args={"amount": s.Number})
    p.tool("read", args={"path": s.String})
    secret = p.mark("secret", regex="hunter2")
    p.runtime(unmatched_tool=s.ALLOW)
    p.policy("risky", on=[shell, pay], require=False, on_pass=s.ALLOW, on_fail=s.WARN)
    p.policy("no_secret_args", on=p.calls, require=~s.event.has(secret), on_pass=s.ALLOW, on_fail=s.BLOCK)
    p.policy("no_secret_results", on=p.results, require=~s.event.has(secret), on_pass=s.ALLOW, on_fail=s.BLOCK)
    compiled = p.compile()
    decide = lambda event: compiled.evaluate(event).decision  # noqa: E731
    assert decide(call("run_shell", 1, {"cmd": "ls"})) == "warn"
    assert decide(call("pay", 1, {"amount": 3})) == "warn"
    assert decide(call("read", 1, {"path": "f"})) == "allow"
    assert decide(call("read", 1, {"path": "hunter2"})) == "block"
    assert decide(done("read", 1, {"path": "f"}, {})) == "allow"
    assert decide(done("pay", 1, {"amount": 3}, {})) == "allow"


def test_marks_and_targets_are_checked_where_they_are_written():
    p = s.Program("bad")
    read = p.tool("read", args={"path": s.String}, result={"text": s.String})
    other = s.Program("other").tool("read")
    tagged = p.mark("tagged", tools=[read])
    for build, expected in [
        (lambda: p.mark("tagged", regex="x"), "declared twice"),
        (lambda: p.mark("empty"), "needs tools=, regex= or ask="),
        (lambda: p.mark("far", tools=[other]), "tools declared on this program"),
        (lambda: p.mark("sure", regex="x", min_score=0.5), "min_score goes with ask="),
        (lambda: p.mark("very", ask="?", min_score=2), "between 0 and 1"),
        (lambda: s.context.has("tagged"), "takes a mark"),
        (lambda: s.event.args.has(tagged), "asked of s.event"),
        (lambda: p.policy("m", on=s.Target("message"), require=True, on_pass=s.ALLOW, on_fail=s.BLOCK),
         "call Program.messages()"),
        (lambda: p.policy("mixed", on=[read, read.result], require=True, on_pass=s.ALLOW, on_fail=s.BLOCK),
         "a list for `on` holds tools"),
    ]:
        with pytest.raises(s.SensysError, match=expected):
            build()
    # A bad pattern in a mark is found when the program compiles.
    broken = p.mark("broken", regex="(unclosed")
    p.policy("uses", on=read, require=~s.event.has(broken), on_pass=s.ALLOW, on_fail=s.BLOCK)
    with pytest.raises(s.SensysError, match="bad pattern"):
        p.compile()


def test_a_program_without_content_policies_is_unchanged():
    def plain():
        p = s.Program("plain")
        pay = p.tool("pay", args={"amount": s.Number})
        p.policy("cap", on=pay, require=s.event.args.amount <= 10, on_pass=s.ALLOW, on_fail=s.BLOCK)
        return p

    words = ('"withheld"', '"context"', '"judgments"', '"message"', '"defaults"')
    text = plain().compile().without_origins().to_json()
    assert not [word for word in words if word in text]
    # Declaring a mark is what turns the extra fields on.
    marked = plain()
    marked.mark("secret", regex="x")
    text = marked.compile().without_origins().to_json()
    assert [word for word in words if word in text] == ['"withheld"', '"context"', '"defaults"']


def test_a_failed_check_is_quoted_as_an_expression_not_a_source_line():
    p = s.Program("worded")
    pay = p.tool("pay", args={"amount": s.Number, "user": s.String})
    last = pay.completed.as_("p").latest()
    p.env(limit=s.Number.default(10), blocked=s.Array(s.String))
    checks = {
        "cap": (s.event.args.amount + 1 <= s.env.limit * 2, "(event.args.amount + 1) <= (env.limit * 2)"),
        "cool": (last.not_exists() | (s.event.metadata.timestamp - last.metadata.timestamp >= s.duration("90s")),
                 "last does not exist or ((event.metadata.timestamp - last.metadata.timestamp) >= 90s)"),
        "listed": (s.event.args.user.not_in(s.env.blocked) & ~(s.event.args.user == "root"),
                   "(event.args.user not in env.blocked) and not (event.args.user == 'root')"),
        "shape": (~s.event.args.user.matches("^x"), "not event.args.user matches '^x'"),
    }
    for name, (check, _) in checks.items():
        p.policy(name, on=pay, lets={"last": last}, require=check, on_pass=s.ALLOW, on_fail=s.BLOCK)
    compiled = p.compile()
    history = [s.tool_event("pay", status="completed", step=1, timestamp=T0, args={"amount": 1, "user": "u"})]
    event = s.tool_event("pay", step=2, timestamp=T0.replace(second=5), args={"amount": 50, "user": "root"})
    decided = compiled.evaluate(event, history, {"blocked": []})
    assert {r["rule"]: r["check"] for r in decided.reasons} == {
        "cap": checks["cap"][1], "cool": checks["cool"][1], "listed": checks["listed"][1],
    }
    assert compiled.evaluate({**event, "args": {"amount": 1, "user": "xavier"}}, [], {"blocked": []}).reasons[0][
        "check"
    ] == checks["shape"][1]


def test_the_program_carries_the_system_prompt_for_the_model():
    def build(program_wide):
        p = s.Program("prompted")
        read = p.tool("read", args={"path": s.String}, result={"text": s.String})
        pricing = p.mark("pricing", ask="Is this internal pricing?")
        rude = p.mark("rude", ask="Is this rude?", system="You review tone only.")
        p.policy("r", on=read.result, require=~(s.event.has(pricing) | s.event.has(rude)),
                 on_pass=s.ALLOW, on_fail=s.BLOCK)
        if program_wide:
            p.decision_model(system="You check support-agent content.")  # after the marks is fine
        return p

    asked = {j["name"]: j.get("system") for j in build(True).compile().judgments}
    assert asked == {"pricing": "You check support-agent content.", "rude": "You review tone only."}
    plain = build(False).compile()
    assert {j["name"]: j.get("system") for j in plain.judgments} == {"pricing": None, "rude": "You review tone only."}
    # The prompt is part of the program: changing it changes the artifact.
    assert build(True).compile().to_cbor() != plain.to_cbor()

    p = s.Program("bad")
    for call, expected in [
        (lambda: p.decision_model(system=" "), "non-empty string"),
        (lambda: p.mark("m", regex="x", system="y"), "system goes with ask="),
        (lambda: p.mark("m", ask="q?", system=""), "non-empty string"),
    ]:
        with pytest.raises(s.SensysError, match=expected):
            call()
