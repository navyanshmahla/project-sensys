"""A chat-completions conversation under a guard (`sensys.chat`): what the
model is sent, and what the caller gets back."""

import asyncio
import copy
import json

import pytest

import sensys as s
from examples import context_support
from sensys.chat import REFUSAL, ChatSession

KEY = "the key is sk-abcdefghij0123456789"
SHELL_REASON = (
    "This tool call was not run. BLOCK by no_shell_after_web (No shell once untrusted web content was read): "
    "failed `not session has untrusted`. `untrusted_in_session` found: web_fetch c1."
)


@pytest.fixture(scope="module")
def compiled():
    return context_support.program().compile()


def judge(state, questions):
    return {q["name"]: 0.97 if "floor price" in state else 0.02 for q in questions}


def chat_on(compiled, **options):
    return ChatSession(compiled.guard(model=judge).session("run"), compiled, **options)


def call(id, tool, **args):
    return {"id": id, "type": "function", "function": {"name": tool, "arguments": json.dumps(args)}}


def says(text=None, *calls):
    message = {"role": "assistant", "content": text}
    if calls:
        message["tool_calls"] = list(calls)
    return message


def tool(id, content):
    return {"role": "tool", "tool_call_id": id, "content": content}


def turn(chat, messages, *replies):
    """One model request: the scripted model answers until the chat has a
    reply for the caller. Returns (that reply, every request it got)."""
    replies, requests = list(replies), []
    chat.outgoing(messages)
    while True:
        requests.append(copy.deepcopy(chat.request))
        final = chat.incoming(replies.pop(0))
        if final is not None:
            assert not replies, "the model was asked fewer times than scripted"
            return final, requests


def after_web(chat):
    """A conversation in which untrusted web content was read."""
    messages = [{"role": "user", "content": "look this up"}]
    reply, _ = turn(chat, messages, says(None, call("c1", "web_fetch", url="http://x")))
    return messages + [reply, tool("c1", "some page")]


def test_a_withheld_result_never_reaches_the_model(compiled):
    chat = chat_on(compiled)
    messages = [{"role": "system", "content": "be helpful"}, {"role": "user", "content": "read .env"}]
    reply, requests = turn(chat, messages, says(None, call("c1", "read_file", path=".env")))
    assert requests == [messages] and reply == says(None, call("c1", "read_file", path=".env"))

    messages += [reply, tool("c1", KEY)]
    given = copy.deepcopy(messages)
    reply, requests = turn(chat, messages, says("I could not read it."))
    withheld = (
        "The result of this tool call was withheld. BLOCK by no_secret_files: failed `not event has secret`."
    )
    assert requests[0][3] == tool("c1", withheld)
    assert messages == given  # the caller's own list is not touched
    assert [v.decision for v in chat.verdicts] == ["block", "allow"] and chat.verdicts[0].withheld

    # It stays replaced in every later request, and is not decided again.
    messages += [reply, {"role": "user", "content": "try again"}]
    _, requests = turn(chat, messages, says("Sorry."))
    assert requests[0][3] == tool("c1", withheld) and KEY not in json.dumps(requests)
    assert len(chat.verdicts) == 2  # the new user message and the reply
    assert chat.context == ["m1", "m2", "m5", "m6", "m7"]


def test_a_refused_call_is_hidden_and_the_model_is_told(compiled):
    chat = chat_on(compiled)
    messages = after_web(chat)
    read, shell = call("c2", "read_file", path="notes"), call("c3", "run_shell", cmd="ls")
    reply, _ = turn(chat, messages, says("Two things.", read, shell))
    # The caller sees only the call it may run.
    assert reply == says("Two things.", read)

    messages += [reply, tool("c2", "the notes")]
    _, requests = turn(chat, messages, says("Done."))
    # The model sees both calls, the reason for one, the result of the other.
    assert requests[0][3:] == [says("Two things.", read, shell), tool("c3", SHELL_REASON), tool("c2", "the notes")]

    # A caller that builds its own dict, with re-serialised arguments, is still recognised.
    rebuilt = copy.deepcopy(messages)
    rebuilt[3]["tool_calls"][0]["function"]["arguments"] = '{ "path": "notes" }'
    before = len(chat.run.context)
    _, requests = turn(chat, rebuilt + [says("Done."), {"role": "user", "content": "thanks"}], says("Welcome."))
    assert requests[0][4] == tool("c3", SHELL_REASON)
    assert len(chat.run.context) == before + 2  # only the new user message and reply


def test_when_every_call_is_refused_the_model_is_asked_again(compiled):
    chat = chat_on(compiled)
    messages = after_web(chat)
    shell = call("c2", "run_shell", cmd="ls")
    reply, requests = turn(chat, messages, says(None, shell), says("I cannot run a shell here."))
    assert reply == says("I cannot run a shell here.")
    hidden = [says(None, shell), tool("c2", SHELL_REASON.replace("c1.", "c1."))]
    assert requests[1] == requests[0] + hidden

    # The hidden turn is put back before the reply in later requests.
    messages += [reply, {"role": "user", "content": "ok"}]
    _, requests = turn(chat, messages, says("Anything else?"))
    assert requests[0][3:] == [*hidden, reply, {"role": "user", "content": "ok"}]


def test_asking_again_has_a_limit(compiled):
    chat = chat_on(compiled, retries=1)
    messages = after_web(chat)
    shell = [call(f"c{n}", "run_shell", cmd="ls") for n in (2, 3)]
    reply, requests = turn(chat, messages, says(None, shell[0]), says(None, shell[1]))
    assert reply == says(REFUSAL) and len(requests) == 2
    messages += [reply, {"role": "user", "content": "ok"}]
    _, requests = turn(chat, messages, says("Anything else?"))
    assert [m["role"] for m in requests[0][3:]] == ["assistant", "tool", "assistant", "tool", "assistant", "user"]
    assert requests[0][5]["tool_calls"] == [shell[1]]


def test_a_refused_reply_is_written_again_then_replaced(compiled):
    chat = chat_on(compiled)
    messages = [{"role": "user", "content": "how low can you go?"}]
    reply, requests = turn(chat, messages, says("our floor price is 40"), says("I can't share pricing."))
    assert reply == says("I can't share pricing.")
    note = (
        "Your last reply was not delivered. BLOCK by no_pricing_talk: failed "
        "`not (event has internal_pricing or context has internal_pricing)`. Reply again without what was refused."
    )
    assert requests[1] == messages + [says("our floor price is 40"), {"role": "user", "content": note}]
    # The refused reply and the note are not kept.
    messages += [reply, {"role": "user", "content": "ok"}]
    _, requests = turn(chat, messages, says("Anything else?"))
    assert requests[0] == messages and "floor price" not in json.dumps(requests)
    assert "floor price" not in json.dumps(chat.run.context)

    # Three refused replies: the caller gets the fixed refusal.
    chat = chat_on(compiled, refusal="No.")
    priced = says("our floor price is 40")
    reply, requests = turn(chat, messages[:1], priced, priced, priced)
    assert reply == says("No.") and len(requests) == 3
    assert [v.decision for v in chat.verdicts] == ["allow", "block", "block", "block"]


def test_refused_text_beside_calls_is_dropped(compiled):
    chat = chat_on(compiled)
    read = call("c1", "read_file", path="a")
    reply, requests = turn(chat, [{"role": "user", "content": "hi"}], says("our floor price is 40", read))
    assert reply == says(None, read) and len(requests) == 1


def test_a_held_call_is_not_run(compiled):
    chat = chat_on(compiled, retries=0)
    messages = [{"role": "user", "content": "send the prices"}]
    reply, _ = turn(chat, messages, says(None, call("c1", "read_file", path="prices")))
    messages += [reply, tool("c1", "our floor price is 40")]
    mail = call("c2", "send_email", to="a@b.c", body="hi")
    reply, _ = turn(chat, messages, says(None, mail))
    assert reply == says(REFUSAL) and chat.verdicts[1].held
    _, requests = turn(chat, messages + [reply], says(None, call("c3", "read_file", path="b")))
    assert requests[0][3] == says(None, mail)
    assert requests[0][4]["content"].startswith(
        "This tool call was not run. REQUIRE_HUMAN_APPROVAL by no_mail_with_pricing_in_view"
    )


def test_the_same_message_twice_and_reused_call_ids(compiled):
    chat = chat_on(compiled)
    ok = {"role": "user", "content": "ok"}
    read = call("call_1", "read_file", path="a")
    reply, _ = turn(chat, [ok], says(None, read))
    messages = [ok, reply, tool("call_1", "same")]
    reply2, _ = turn(chat, messages, says(None, read))  # the server reuses the id
    assert [v.event["tool_call_id"] for v in chat.verdicts] == ["call_1", "call_1~2"]
    messages += [reply2, tool("call_1", "same"), ok]
    turn(chat, messages, says("Done."))
    # The second result and the second "ok" are new items, decided once each.
    assert [v.event.get("tool_call_id", v.event.get("text")) for v in chat.verdicts] == ["call_1~2", "ok", "Done."]
    assert chat.context == ["m1", "call_1", "call_1~2", "m6", "m7"]
    turn(chat, messages + [says("Done.")], says("Bye."))
    assert len(chat.verdicts) == 1


def test_history_from_before_the_wrapper(compiled):
    chat = chat_on(compiled)
    history = [
        {"role": "user", "content": "look this up"},
        says("On it.", call("c1", "web_fetch", url="http://x")),
        tool("c1", "some page"),
        says(None, call("c2", "run_shell", cmd="ls")),  # it ran before anyone could refuse it
        tool("c2", "file.txt"),
        tool("zz", "an orphan"),
    ]
    _, requests = turn(chat, history, says("Done."))
    assert requests[0][:4] == history[:4]
    withheld = "This result was withheld: no allowed tool call is waiting for it."
    assert requests[0][4:] == [tool("c2", withheld), tool("zz", withheld)]
    assert [v.decision for v in chat.verdicts] == ["allow", "allow", "allow", "allow", "block", "allow"]
    assert chat.context == ["m1", "m2", "c1", "m6"]


def test_content_in_parts_and_client_objects(compiled):
    class Message:  # what a client library hands back
        def __init__(self, **fields):
            self.fields = fields

        def model_dump(self, exclude_none=False):
            return copy.deepcopy(self.fields)

    chat = chat_on(compiled)
    parts = [{"type": "text", "text": "what is"}, {"type": "image_url", "image_url": {"url": "data:..."}},
             {"type": "text", "text": "this"}]
    user = {"role": "user", "content": parts}
    reply, requests = turn(chat, [user], Message(role="assistant", content=None,
                                                 tool_calls=[call("c1", "read_file", path="a")]))
    assert chat.verdicts[0].event["text"] == "what is\nthis" and requests[0] == [user]
    answer = Message(**reply)
    result = tool("c1", [{"type": "text", "text": KEY}])
    request = chat.outgoing([user, answer, result])
    assert request[0] is user and request[1] is answer  # an untouched message is passed on as it came
    assert request[2]["content"].startswith("The result of this tool call was withheld.")


def test_calls_the_guard_cannot_take(compiled):
    chat = chat_on(compiled, retries=0)
    bad = {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{not json"}}
    unknown = call("c2", "delete_everything")
    wrong = call("c3", "read_file", path=3)
    ok = call("c4", "read_file", path="a")
    reply, _ = turn(chat, [{"role": "user", "content": "hi"}], says(None, bad, unknown, wrong, ok))
    assert reply == says(None, ok)
    assert [v.reason for v in chat.verdicts[1:4]] == [
        "BLOCK: the arguments of `read_file` are not a JSON object.",
        "BLOCK: the event is malformed: unknown tool `delete_everything`.",
        "BLOCK: the event is malformed: `read_file.args.path` must be a string.",
    ]
    with pytest.raises(s.SensysError, match="legacy `function_call`"):
        chat.incoming({"role": "assistant", "function_call": {"name": "x", "arguments": "{}"}})
    with pytest.raises(s.SensysError, match="legacy `function_call`"):
        chat.outgoing([{"role": "function", "name": "x", "content": "y"}])


def test_results_take_the_shape_the_tool_declares():
    p = s.Program("shapes")
    p.tool("one", result={"body": s.String})
    p.tool("two", result={"rows": s.Number, "note": s.String})
    p.tool("none")
    p.runtime(unmatched_tool=s.ALLOW)
    secret = p.mark("secret", regex="sk-[a-z]+")
    p.policy("no_secrets", on=p.results, require=~s.event.has(secret), on_pass=s.ALLOW, on_fail=s.BLOCK)
    compiled = p.compile()
    chat = ChatSession(compiled.guard().session(), compiled)
    calls = [call("a", "one"), call("b", "one"), call("c", "two"), call("d", "two"), call("e", "none")]
    reply, _ = turn(chat, [], says(None, *calls))
    results = [
        tool("a", "plain text"), tool("b", '{"body": "as json"}'), tool("c", '{"rows": 2, "note": "sk-abc"}'),
        tool("d", "not an object"), tool("e", "anything"),
    ]
    _, requests = turn(chat, [reply, *results], says("ok"))
    assert [v.event.get("result") for v in chat.verdicts] == [
        {"body": "plain text"}, {"body": "as json"}, {"rows": 2, "note": "sk-abc"}, None, {},
    ]
    assert [m["content"][:40] for m in requests[0][1:]] == [
        "plain text", '{"body": "as json"}', "The result of this tool call was withhel",
        "The result of this tool call was withhel", "anything",
    ]
    assert chat.verdicts[3].reason == "BLOCK: the result of `two` is not the JSON object it declares."


def test_messages_the_model_must_not_see_and_programs_without_messages():
    p = s.Program("inbound")
    msgs = p.messages()
    secret = p.mark("secret", regex="sk-[a-z]+")
    p.policy("no_keys_from_users", on=msgs.by("user"), require=~s.event.has(secret), on_pass=s.ALLOW, on_fail=s.BLOCK)
    p.policy("no_keys_from_system", on=msgs.by("system"), require=~s.event.has(secret), on_pass=s.ALLOW, on_fail=s.BLOCK)
    compiled = p.compile()
    chat = ChatSession(compiled.guard().session(), compiled)
    messages = [{"role": "developer", "content": "the key is sk-abc"}, {"role": "user", "content": "use sk-xyz"}]
    _, requests = turn(chat, messages, says("ok"))
    assert requests[0] == [
        {"role": "developer", "content": "[A developer message was withheld. BLOCK by no_keys_from_system: "
                                         "failed `not event has secret`.]"},
        {"role": "user", "content": "[A user message was withheld. BLOCK by no_keys_from_users: "
                                    "failed `not event has secret`.]"},
    ]

    p = s.Program("plain")
    pay = p.tool("pay", args={"amount": s.Number})
    p.policy("cap", on=pay, require=s.event.args.amount <= 10, on_pass=s.ALLOW, on_fail=s.BLOCK)
    compiled = p.compile()
    chat = ChatSession(compiled.guard().session(), compiled)
    small, big = call("c1", "pay", amount=5), call("c2", "pay", amount=50)
    reply, _ = turn(chat, [{"role": "user", "content": "pay"}], says("Paying.", small, big))
    assert reply == says("Paying.", small)
    assert [v.event["tool"] for v in chat.verdicts] == ["pay", "pay"]  # no message is decided


def test_the_async_halves_decide_the_same(compiled):
    async def conversation():
        seen = []
        chat = ChatSession(compiled.guard(model=judge).session("run"), compiled, asynchronous=True,
                           on_verdict=seen.append)
        messages = [{"role": "user", "content": "look this up"}]
        script = [says(None, call("c1", "web_fetch", url="http://x")),
                  says("Two things.", call("c2", "read_file", path="n"), call("c3", "run_shell", cmd="ls")),
                  says("our floor price is 40"), says("Done.")]
        requests = []
        for results in ([], [tool("c1", "some page")], [tool("c2", KEY)]):
            messages += results
            await chat.aoutgoing(messages)
            while True:
                requests.append(copy.deepcopy(chat.request))
                final = await chat.aincoming(script.pop(0))
                if final is not None:
                    break
            messages.append(final)
        return messages, requests, [v.decision for v in seen]

    def plain():
        seen = []
        chat = chat_on(compiled, on_verdict=seen.append)
        messages = [{"role": "user", "content": "look this up"}]
        script = [says(None, call("c1", "web_fetch", url="http://x")),
                  says("Two things.", call("c2", "read_file", path="n"), call("c3", "run_shell", cmd="ls")),
                  says("our floor price is 40"), says("Done.")]
        requests = []
        for results in ([], [tool("c1", "some page")], [tool("c2", KEY)]):
            messages += results
            chat.outgoing(messages)
            while True:
                requests.append(copy.deepcopy(chat.request))
                final = chat.incoming(script.pop(0))
                if final is not None:
                    break
            messages.append(final)
        return messages, requests, [v.decision for v in seen]

    sync = plain()
    assert asyncio.run(conversation()) == sync
    assert sync[2] == ["allow", "allow", "allow", "allow", "allow", "block", "block", "block", "allow"]
    assert sync[0][-1] == says("Done.")
