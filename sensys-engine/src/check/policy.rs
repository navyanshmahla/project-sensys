//! Policy outcomes and the final decision, following `Interpreter::policy`
//! and `evaluate_ir` in `optimizer/reference/ir.rs`.
use super::expr::{Ex, Scope};
use crate::policy_ir::{DecisionIr, PolicyRuleIr};
use z3::ast::Int;

pub(crate) const NOT_APPLICABLE: i64 = 0;
pub(crate) const PASS: i64 = 1;
pub(crate) const FAIL: i64 = 2;
pub(crate) const MISSING: i64 = 3;
pub(crate) const ERROR: i64 = 4;

/// Severity of "no decision" (policy not applicable).
pub(crate) const NONE: i64 = -1;

pub(crate) fn severity(d: DecisionIr) -> i64 {
    match d {
        DecisionIr::Allow => 0,
        DecisionIr::Warn => 1,
        DecisionIr::RequireHumanApproval => 2,
        DecisionIr::Block => 3,
    }
}

pub(crate) struct PolicySyms {
    /// One of NOT_APPLICABLE, PASS, FAIL, MISSING, ERROR.
    pub outcome: Int,
    /// Decision severity, or NONE when not applicable.
    pub decision: Int,
}

fn k(v: i64) -> Int {
    Int::from_i64(v)
}

/// Trigger filters (false: not applicable), then requirements (first false:
/// FAIL); a fault anywhere is MISSING or ERROR. The trigger tool is matched
/// by the caller, which only encodes policies of the proposed tool.
pub(crate) fn policy(ex: &Ex, p: &PolicyRuleIr) -> PolicySyms {
    let scope = Scope::default();
    let mut outcome = k(PASS);
    for (checks, on_false) in [(&p.requirements, FAIL), (&p.trigger.filters, NOT_APPLICABLE)] {
        for check in checks.iter().rev() {
            let b = ex.boolean(check, &scope);
            outcome = b.error.ite(&k(ERROR), &b.missing.ite(&k(MISSING), &b.b.ite(&outcome, &k(on_false))));
        }
    }
    let e = &p.effects;
    let decision = outcome.eq(k(NOT_APPLICABLE)).ite(
        &k(NONE),
        &outcome.eq(k(PASS)).ite(
            &k(severity(e.on_pass)),
            &outcome.eq(k(FAIL)).ite(
                &k(severity(e.on_fail)),
                &outcome.eq(k(MISSING)).ite(&k(severity(e.on_missing)), &k(severity(e.on_error))),
            ),
        ),
    );
    PolicySyms { outcome, decision }
}

/// Most severe applicable decision, or `unmatched` when none applies.
pub(crate) fn final_decision<'a>(decisions: impl Iterator<Item = &'a Int>, unmatched: DecisionIr) -> Int {
    let mut max = k(NONE);
    for d in decisions {
        max = d.gt(&max).ite(d, &max);
    }
    max.eq(k(NONE)).ite(&k(severity(unmatched)), &max)
}
