"""The refund examples from internal/docs/sensys-examples.mdx, in Python."""

import sensys as s


def program() -> s.Program:
    p = s.Program("docs", version="1", environment_id="test")

    verify = p.tool(
        "verify_refund_candidate",
        args={"case_id": s.String, "customer_id": s.String},
        result={"eligible": s.Boolean, "verification_id": s.String},
    )
    approve = p.tool(
        "approve_refund",
        args={"case_id": s.String},
        result={"approved": s.Boolean, "approval_id": s.String},
    )
    refund = p.tool(
        "send_refund",
        args={
            "case_id": s.String,
            "customer_id": s.String,
            "amount": s.Number,
            "verification_id": s.String,
            "approval_id": s.String.optional(),
        },
        result={"refund_id": s.String},
    )
    env = p.env(daily_refund_limit=s.Number.default(1000), blocked_customers=s.Array(s.String))
    p.agents("support_agent", "compliance_agent")
    p.runtime(unmatched_tool=s.ALLOW, max_lateness="30s")
    event = s.event

    verification = (
        verify.completed.as_("v")
        .where(lambda v: v.args.case_id == event.args.case_id)
        .where(lambda v: v.args.customer_id == event.args.customer_id)
        .before(event.step)
        .latest()
    )
    p.policy(
        "refund_requires_verification",
        description="A refund needs an eligible verification for the same case and customer.",
        on=refund,
        lets={"verification": verification},
        require=[
            verification.exists(),
            verification.result.eligible,
            verification.result.verification_id == event.args.verification_id,
        ],
        on_pass=s.ALLOW,
        on_fail=s.BLOCK,
    )

    approval = (
        approve.completed.as_("a")
        .where(lambda a: a.metadata.agent_id == "compliance_agent")
        .where(lambda a: a.args.case_id == event.args.case_id)
        .where(lambda a: a.result.approved)
        .before(event.step)
        .latest()
    )
    p.policy(
        "high_value_refund_requires_compliance",
        on=refund,
        where=event.args.amount > 500,
        lets={"approval": approval},
        require=[approval.exists(), approval.result.approval_id == event.args.approval_id],
        on_pass=s.ALLOW,
        on_fail=s.REQUIRE_HUMAN_APPROVAL,
        on_missing=s.REQUIRE_HUMAN_APPROVAL,
    )

    previous = (
        refund.completed.as_("r")
        .where(lambda r: r.args.case_id == event.args.case_id)
        .before(event.step)
        .first()
    )
    p.policy(
        "prevent_duplicate_refund",
        on=refund,
        lets={"previous": previous},
        require=previous.not_exists(),
        on_pass=s.ALLOW,
        on_fail=s.BLOCK,
    )

    refunded_today = (
        refund.completed.as_("r")
        .where(lambda r: r.args.customer_id == event.args.customer_id)
        .within("24h")
        .sum(lambda r: r.args.amount)
    )
    p.policy(
        "daily_refund_cap",
        on=refund,
        lets={"refunded_today": refunded_today},
        require=refunded_today + event.args.amount <= env.daily_refund_limit,
        on_pass=s.ALLOW,
        on_fail=s.BLOCK,
    )

    recent = refund.completed.as_("r").within("1m").count()
    failures = (
        refund.failed.as_("f")
        .where(lambda f: f.args.customer_id == event.args.customer_id)
        .within(steps=8)
        .count()
    )
    p.policy(
        "refund_rate_and_failure_breaker",
        on=refund,
        lets={"recent": recent, "failures": failures},
        require=[recent < 20, failures < 3, event.args.customer_id.not_in(env.blocked_customers)],
        on_pass=s.ALLOW,
        on_fail=s.BLOCK,
    )

    last = (
        refund.completed.as_("r")
        .where(lambda r: r.args.customer_id == event.args.customer_id)
        .before(event.step)
        .latest()
    )
    p.policy(
        "refund_cooldown",
        on=refund,
        lets={"last": last},
        require=last.not_exists() | (event.metadata.timestamp - last.metadata.timestamp >= s.duration("15m")),
        on_pass=s.ALLOW,
        on_fail=s.WARN,
    )

    verified = (
        refund.completed.as_("r")
        .join(verify.completed.as_("v"), on=lambda r, v: v.args.case_id == r.args.case_id)
        .where(lambda r, v: v.result.eligible)
        .within("24h")
        .all(lambda r, v: s.record(customer=r.args.customer_id, amount=r.args.amount))
    )
    totals = (
        verified.rows("x")
        .group_by(lambda x: x.customer)
        .having(lambda x: s.count() > 1)
        .order_by(lambda x: s.sum(x.amount), desc=True)
        .all(lambda x: s.record(customer=x.customer, total=s.sum(x.amount), refunds=s.count()))
    )
    p.policy(
        "verified_refunds_per_customer",
        on=refund,
        lets={"verified": verified, "totals": totals},
        require=[
            s.all(totals, lambda t: t.total <= env.daily_refund_limit),
            s.none(totals, lambda t: t.refunds > 5),
        ],
        on_pass=s.ALLOW,
        on_fail=s.REQUIRE_HUMAN_APPROVAL,
        on_error=s.BLOCK,
    )
    return p
