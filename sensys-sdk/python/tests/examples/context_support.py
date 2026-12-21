"""Policies on what is in the model's context: what a call may carry, what
may enter the context, and what the agent may say."""

import sensys as s


def program() -> s.Program:
    p = s.Program("support")
    read = p.tool("read_file", args={"path": s.String}, result={"text": s.String})
    fetch = p.tool("web_fetch", args={"url": s.String}, result={"body": s.String})
    send = p.tool("send_email", args={"to": s.String, "body": s.String})
    shell = p.tool("run_shell", args={"cmd": s.String})
    msgs = p.messages()
    p.runtime(unmatched_tool=s.ALLOW)

    secret = p.mark("secret", regex=r"sk-[A-Za-z0-9]{20,}")
    untrusted = p.mark("untrusted", tools=[fetch])
    pricing = p.mark("internal_pricing", ask="Does this contain internal pricing?", min_score=0.9)

    # 1. Tool calls.
    p.policy("no_shell_after_web", on=shell, require=~s.session.has(untrusted),
             description="No shell once untrusted web content was read.",
             on_pass=s.ALLOW, on_fail=s.BLOCK)
    p.policy("no_key_in_email", on=send, require=~s.event.has(secret),
             on_pass=s.ALLOW, on_fail=s.BLOCK)
    p.policy("no_mail_with_pricing_in_view", on=send, require=~s.context.has(pricing),
             on_pass=s.ALLOW, on_fail=s.REQUIRE_HUMAN_APPROVAL)
    # 2. Further data access: keep a result out of the context.
    p.policy("no_secret_files", on=read.result, require=~s.event.has(secret),
             on_pass=s.ALLOW, on_fail=s.BLOCK)
    # 3. What the agent says.
    p.policy("no_pricing_talk", on=msgs.by("agent"),
             require=~(s.event.has(pricing) | s.context.has(pricing)),
             on_pass=s.ALLOW, on_fail=s.BLOCK)
    return p
