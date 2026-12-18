//! Policy outcomes as formulas, and the warnings drawn from them.
use super::atoms::Builder;
use super::formula::{Dnf, Vars};
use super::report::{CheckReport, Finding, FindingKind, SourceRef, CHECK_FORMAT};
use super::source::Sources;
use crate::policy_ir::{CompiledPolicyProgramIr, DecisionIr, PolicyRuleIr};

fn decision(d: DecisionIr) -> &'static str {
    match d {
        DecisionIr::Allow => "ALLOW",
        DecisionIr::Warn => "WARN",
        DecisionIr::RequireHumanApproval => "REQUIRE_HUMAN_APPROVAL",
        DecisionIr::Block => "BLOCK",
    }
}

/// When a policy (of the proposed tool) ends in each outcome, following
/// `Interpreter::policy` in `optimizer/reference/ir.rs`: filters in order
/// (FALSE: not applicable), then requirements in order (FALSE: FAIL); the
/// first fault anywhere is MISSING or ERROR.
pub(crate) struct Outcomes {
    /// Read by the replay tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub not_applicable: Dnf,
    pub pass: Dnf,
    pub fail: Dnf,
    pub missing: Dnf,
    pub error: Dnf,
    /// Any outcome but not applicable.
    pub applies: Dnf,
}

/// `None` when a formula outgrew the cap: the policy gets no warnings.
pub(crate) fn outcomes(b: &mut Builder, p: &PolicyRuleIr) -> Option<Outcomes> {
    let mut prefix = Dnf::verum();
    let (mut not_applicable, mut fail) = (Dnf::falsum(), Dnf::falsum());
    let (mut missing, mut error) = (Dnf::falsum(), Dnf::falsum());
    for (checks, filters) in [(&p.trigger.filters, true), (&p.requirements, false)] {
        for check in checks {
            let c = b.cases(check);
            let vars = &b.vars;
            let stop = prefix.and(vars, &c.f)?;
            if filters {
                not_applicable = not_applicable.or(&stop)?;
            } else {
                fail = fail.or(&stop)?;
            }
            missing = missing.or(&prefix.and(vars, &c.m)?)?;
            error = error.or(&prefix.and(vars, &c.e)?)?;
            prefix = prefix.and(vars, &c.t)?;
        }
    }
    let applies = prefix.or(&fail)?.or(&missing)?.or(&error)?;
    Some(Outcomes { not_applicable, pass: prefix, fail, missing, error, applies })
}

fn same_rule(a: &PolicyRuleIr, b: &PolicyRuleIr) -> bool {
    a.trigger == b.trigger
        && a.bindings == b.bindings
        && a.requirements == b.requirements
        && a.effects == b.effects
}

fn severity(d: DecisionIr) -> i8 {
    match d {
        DecisionIr::Allow => 0,
        DecisionIr::Warn => 1,
        DecisionIr::RequireHumanApproval => 2,
        DecisionIr::Block => 3,
    }
}

/// Each outcome with its decision's severity; not applicable is -1, below
/// every decision (as in `evaluate_ir`).
fn decided<'o>(p: &PolicyRuleIr, o: &'o Outcomes) -> [(&'o Dnf, i8, Option<DecisionIr>); 5] {
    let e = &p.effects;
    [
        (&o.not_applicable, -1, None),
        (&o.pass, severity(e.on_pass), Some(e.on_pass)),
        (&o.fail, severity(e.on_fail), Some(e.on_fail)),
        (&o.missing, severity(e.on_missing), Some(e.on_missing)),
        (&o.error, severity(e.on_error), Some(e.on_error)),
    ]
}

/// Whether `a` always decides at least as severely as `b` whenever `b`
/// applies, so `b` never changes the final decision (the most severe one).
/// On success, the decisions `a` can make while `b` applies, most severe first.
fn covers(vars: &Vars, a: (&PolicyRuleIr, &Outcomes), b: (&PolicyRuleIr, &Outcomes)) -> Option<Vec<DecisionIr>> {
    let (theirs, mine) = (decided(a.0, a.1), decided(b.0, b.1));
    for (da, sa, _) in &theirs {
        for (db, sb, _) in &mine[1..] {
            if sa < sb && da.and(vars, db)?.is_sat() {
                return None;
            }
        }
    }
    let mut out: Vec<DecisionIr> = theirs[1..]
        .iter()
        .filter(|(da, _, _)| da.and(vars, &b.1.applies).is_none_or(|d| d.is_sat()))
        .filter_map(|(_, _, d)| *d)
        .collect();
    out.sort_by_key(|d| -severity(*d));
    out.dedup();
    Some(out)
}

/// A finding before grouping. `subject`: the policy (or policy pair) the
/// problem is about; `because`: indexes of raw findings it follows from.
pub(super) struct Raw {
    pub kind: FindingKind,
    pub tool: String,
    pub policies: Vec<String>,
    pub message: String,
    pub sources: Vec<SourceRef>,
    pub subject: Vec<String>,
    pub because: Vec<usize>,
}

pub(crate) fn check_program(program: &CompiledPolicyProgramIr, sources: Option<&Sources>) -> CheckReport {
    let mut raw: Vec<Raw> = Vec::new();
    let src = |p: &PolicyRuleIr, filters: bool, requirements: bool| -> Vec<SourceRef> {
        sources.map(|s| s.refs(&p.policy_id, filters, requirements)).unwrap_or_default()
    };
    let ids = |ps: &[&PolicyRuleIr]| ps.iter().map(|p| p.policy_id.clone()).collect::<Vec<_>>();
    for tool in &program.tool_registry {
        let policies: Vec<&PolicyRuleIr> =
            program.bundle.policies.iter().filter(|p| p.trigger.tool == tool.name).collect();
        let mut b = Builder::new(tool, program.environment.as_ref());
        // Policies that apply somewhere, with their outcomes.
        let mut live: Vec<(&PolicyRuleIr, Outcomes)> = Vec::new();
        let warn = |raw: &mut Vec<Raw>, kind, subject: &[&PolicyRuleIr], policies: &[&PolicyRuleIr], message: String, sources| {
            raw.push(Raw {
                kind,
                tool: tool.name.clone(),
                policies: ids(policies),
                message,
                sources,
                subject: ids(subject),
                because: Vec::new(),
            });
            raw.len() - 1
        };

        for (i, &p) in policies.iter().enumerate() {
            let id = &p.policy_id;
            if let Some(&earlier) = policies[..i].iter().find(|q| same_rule(q, p)) {
                let mut refs = sources.map(|s| s.decl(&earlier.policy_id)).unwrap_or_default();
                refs.extend(sources.map(|s| s.decl(id)).unwrap_or_default());
                let message = format!("`{id}` is identical to `{}`", earlier.policy_id);
                warn(&mut raw, FindingKind::DuplicatePolicy, &[p], &[p, earlier], message, refs);
                continue;
            }
            let Some(o) = outcomes(&mut b, p) else { continue };
            if !o.applies.is_sat() {
                let message = format!("`{id}` never applies: its WHERE filters can never all hold");
                warn(&mut raw, FindingKind::DeadPolicy, &[p], &[p], message, src(p, true, false));
                continue;
            }
            if !p.requirements.is_empty() {
                if !o.pass.is_sat() {
                    let message = format!(
                        "`{id}` can never pass: whenever it applies, its requirements fail{}, so ON PASS {} is unreachable",
                        if o.missing.is_sat() || o.error.is_sat() { " or fault" } else { "" },
                        decision(p.effects.on_pass)
                    );
                    warn(&mut raw, FindingKind::NeverPasses, &[p], &[p], message, src(p, true, true));
                } else if !o.fail.is_sat() && !o.missing.is_sat() && !o.error.is_sat() {
                    let message = format!("`{id}` can never fail: whenever it applies, its requirements hold");
                    warn(&mut raw, FindingKind::NeverFails, &[p], &[p], message, src(p, true, true));
                }
                if p.effects.on_pass == p.effects.on_fail {
                    let message = format!(
                        "`{id}` decides {} on both PASS and FAIL, so its requirements never change the decision",
                        decision(p.effects.on_pass)
                    );
                    let refs = sources.map(|s| s.effects(id)).unwrap_or_default();
                    warn(&mut raw, FindingKind::OutcomeIgnored, &[p], &[p], message, refs);
                }
            }
            live.push((p, o));
        }

        // Covered policies. When two cover each other, the later one is
        // reported as covered by the earlier.
        let vars = &b.vars;
        let mut covered: Vec<(usize, usize, usize)> = Vec::new(); // (covered, by, finding)
        for (j, (pb, ob)) in live.iter().enumerate() {
            let by = live.iter().enumerate().find_map(|(i, (pa, oa))| {
                if i == j {
                    return None;
                }
                let decisions = covers(vars, (pa, oa), (pb, ob))?;
                let mutual = covers(vars, (pb, ob), (pa, oa)).is_some();
                (!mutual || i < j).then_some((i, decisions))
            });
            let Some((i, decisions)) = by else { continue };
            let pa = live[i].0;
            let names: Vec<&str> = decisions.iter().map(|d| decision(*d)).collect();
            let message = format!(
                "`{}` never changes the decision: whenever it applies, `{}` already decides {}",
                pb.policy_id,
                pa.policy_id,
                names.join(" or ")
            );
            let mut refs = src(pb, true, true);
            refs.extend(src(pa, true, true));
            let f = warn(&mut raw, FindingKind::CoveredPolicy, &[pb], &[pb, pa], message, refs);
            covered.push((j, i, f));
        }

        // Conflicts between policies that can each pass. A conflict that the
        // coverage of one policy by the other explains is a note under it.
        for (i, (pa, oa)) in live.iter().enumerate() {
            for (k, (pc, oc)) in live.iter().enumerate().skip(i + 1) {
                if pa.requirements.is_empty() || pc.requirements.is_empty() || !oa.pass.is_sat() || !oc.pass.is_sat() {
                    continue;
                }
                let Some(both_apply) = oa.applies.and(vars, &oc.applies) else { continue };
                let Some(both_pass) = oa.pass.and(vars, &oc.pass) else { continue };
                if !both_apply.is_sat() || both_pass.is_sat() {
                    continue;
                }
                let message = format!(
                    "`{}` and `{}` can never both pass: whenever both apply, at least one of them fails",
                    pa.policy_id, pc.policy_id
                );
                let mut refs = src(pa, true, true);
                refs.extend(src(pc, true, true));
                let explained = covered.iter().find(|(c, by, _)| (*c, *by) == (k, i) || (*c, *by) == (i, k));
                let subject: Vec<&PolicyRuleIr> = match explained {
                    Some((c, _, _)) => vec![live[*c].0],
                    None => vec![pa, pc],
                };
                let f = warn(&mut raw, FindingKind::ConflictingPolicies, &subject, &[pa, pc], message, refs);
                if let Some((_, _, cause)) = explained {
                    raw[f].because.push(*cause);
                }
            }
        }
    }
    raw.extend(super::lint::lint(program, sources));
    CheckReport { format: CHECK_FORMAT, findings: group(program, raw) }
}

/// One problem per subject: its most severe finding is the headline, the rest
/// are notes. Problems are ordered by tier, then by where their first policy
/// appears in the bundle; notes by tier, then as found.
fn group(program: &CompiledPolicyProgramIr, raw: Vec<Raw>) -> Vec<Finding> {
    let position = |id: &str| program.bundle.policies.iter().position(|p| p.policy_id == id).unwrap_or(usize::MAX);
    let mut groups: Vec<(&[String], Vec<usize>)> = Vec::new();
    for (i, r) in raw.iter().enumerate() {
        match groups.iter_mut().find(|(s, _)| *s == r.subject.as_slice()) {
            Some((_, members)) => members.push(i),
            None => groups.push((&r.subject, vec![i])),
        }
    }
    for (_, members) in groups.iter_mut() {
        members.sort_by_key(|&i| (raw[i].kind.tier(), i));
    }
    groups.sort_by_key(|(subject, members)| {
        (raw[members[0]].kind.tier(), subject.iter().map(|s| position(s)).min().unwrap_or(usize::MAX))
    });
    let order: Vec<(usize, usize)> = groups
        .iter()
        .flat_map(|(_, members)| members.iter().map(move |&i| (i, members[0])))
        .collect();
    let new_id = |old: usize| order.iter().position(|(i, _)| *i == old).expect("every finding is grouped");
    order
        .iter()
        .enumerate()
        .map(|(id, &(i, head))| {
            let r = &raw[i];
            Finding {
                id,
                group: new_id(head),
                primary: i == head,
                kind: r.kind,
                tool: r.tool.clone(),
                policies: r.policies.clone(),
                message: r.message.clone(),
                sources: r.sources.clone(),
                because: r.because.iter().map(|&c| new_id(c)).collect(),
            }
        })
        .collect()
}
