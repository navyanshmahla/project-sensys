//! Rule outcomes as formulas, and the warnings drawn from them.
use super::atoms::Builder;
use super::formula::{Dnf, Vars};
use super::report::{CheckReport, Finding, FindingKind, SourceRef, CHECK_FORMAT};
use super::source::Sources;
use crate::core_ir::ext::{OutputKind, Registry};
use crate::core_ir::ir::{CoreProgram, Rule};
use crate::core_ir::tools::matched_tool;
use crate::core_ir::validate::event_fields;
use crate::optimizer::reference::value::literal;
use crate::optimizer::reference::Value;
use crate::core_ir::ir::LiteralIr;

/// When a rule ends in each outcome, following `core_ir::eval`: trigger
/// filters in order (FALSE: not applicable), then checks in order (FALSE:
/// FAIL); the first fault anywhere is MISSING or ERROR.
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

/// `None` when a formula outgrew the cap: the rule gets no warnings.
pub(crate) fn outcomes(b: &mut Builder, p: &Rule) -> Option<Outcomes> {
    let mut prefix = Dnf::verum();
    let (mut not_applicable, mut fail) = (Dnf::falsum(), Dnf::falsum());
    let (mut missing, mut error) = (Dnf::falsum(), Dnf::falsum());
    for (checks, filters) in [(&p.trigger.filters, true), (&p.check, false)] {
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

fn same_rule(a: &Rule, b: &Rule) -> bool {
    a.trigger == b.trigger
        && a.lets == b.lets
        && a.nodes == b.nodes
        && a.check == b.check
        && a.case == b.case
        && a.emit == b.emit
}

fn value(v: &LiteralIr) -> Value {
    literal(v).unwrap_or(Value::Missing)
}

/// The output a group of rules emits to, with its kind.
struct Output<'a> {
    kind: &'a dyn OutputKind,
}

impl Output<'_> {
    fn render(&self, v: &LiteralIr) -> String {
        self.kind.render(&value(v))
    }
    fn severity(&self, v: &LiteralIr) -> Option<i64> {
        self.kind.severity(&value(v))
    }
}

/// Each outcome with its value's severity; not applicable is -1, below every
/// value (nothing is emitted). `None` when the output kind has no order.
fn decided<'o>(out: &Output, p: &'o Rule, o: &'o Outcomes) -> Option<[(&'o Dnf, i64, Option<&'o LiteralIr>); 5]> {
    let c = &p.case;
    Some([
        (&o.not_applicable, -1, None),
        (&o.pass, out.severity(&c.pass)?, Some(&c.pass)),
        (&o.fail, out.severity(&c.fail)?, Some(&c.fail)),
        (&o.missing, out.severity(&c.missing)?, Some(&c.missing)),
        (&o.error, out.severity(&c.error)?, Some(&c.error)),
    ])
}

/// Whether `a` always emits at least as severely as `b` whenever `b`
/// applies, so `b` never changes the combined result (the most severe one).
/// On success, the values `a` can emit while `b` applies, most severe first.
fn covers<'r>(out: &Output, vars: &Vars, a: (&'r Rule, &'r Outcomes), b: (&'r Rule, &'r Outcomes)) -> Option<Vec<&'r LiteralIr>> {
    let (theirs, mine) = (decided(out, a.0, a.1)?, decided(out, b.0, b.1)?);
    for (da, sa, _) in &theirs {
        for (db, sb, _) in &mine[1..] {
            if sa < sb && da.and(vars, db)?.is_sat() {
                return None;
            }
        }
    }
    let mut out_values: Vec<(i64, &LiteralIr)> = theirs[1..]
        .iter()
        .filter(|(da, _, _)| da.and(vars, &b.1.applies).is_none_or(|d| d.is_sat()))
        .filter_map(|(_, s, d)| d.map(|d| (*s, d)))
        .collect();
    out_values.sort_by_key(|(s, _)| -s);
    out_values.dedup_by_key(|(s, _)| *s);
    Some(out_values.into_iter().map(|(_, d)| d).collect())
}

/// A finding before grouping. `subject`: the rule (or rule pair) the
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

/// What a rule applies to, for messages: its tool, or else its event kind.
pub(super) fn subject_label(rule: &Rule) -> String {
    matched_tool(&rule.trigger.matching).map_or_else(|| rule.trigger.kind.clone(), str::to_string)
}

pub(crate) fn check_program(program: &CoreProgram, registry: &Registry) -> CheckReport {
    let sources = Sources::new(program);
    let mut raw: Vec<Raw> = Vec::new();
    let src = |p: &Rule, filters: bool, requirements: bool| -> Vec<SourceRef> { sources.refs(&p.id, filters, requirements) };
    let ids = |ps: &[&Rule]| ps.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    // Rules that can apply to the same event and emit to the same output are
    // checked together: same output, kind and field matches.
    let mut groups: Vec<Vec<&Rule>> = Vec::new();
    for rule in &program.rules {
        match groups.iter_mut().find(|g| {
            g[0].emit == rule.emit && g[0].trigger.kind == rule.trigger.kind && g[0].trigger.matching == rule.trigger.matching
        }) {
            Some(group) => group.push(rule),
            None => groups.push(vec![rule]),
        }
    }
    for rules in groups {
        let first = rules[0];
        let Some(kind) = program
            .outputs
            .iter()
            .find(|o| o.name == first.emit)
            .and_then(|o| registry.output(&o.kind))
        else {
            continue;
        };
        let out = Output { kind };
        let Some(fields) = event_fields(program, &first.trigger.kind, &first.trigger.matching) else { continue };
        let label = subject_label(first);
        let mut b = Builder::new(&fields, &program.environment);
        // Rules that apply somewhere, with their outcomes.
        let mut live: Vec<(&Rule, Outcomes)> = Vec::new();
        let warn = |raw: &mut Vec<Raw>, kind, subject: &[&Rule], policies: &[&Rule], message: String, sources| {
            raw.push(Raw {
                kind,
                tool: label.clone(),
                policies: ids(policies),
                message,
                sources,
                subject: ids(subject),
                because: Vec::new(),
            });
            raw.len() - 1
        };

        for (i, &p) in rules.iter().enumerate() {
            let id = &p.id;
            if let Some(&earlier) = rules[..i].iter().find(|q| same_rule(q, p)) {
                let mut refs = sources.decl(&earlier.id);
                refs.extend(sources.decl(id));
                let message = format!("`{id}` is identical to `{}`", earlier.id);
                warn(&mut raw, FindingKind::DuplicatePolicy, &[p], &[p, earlier], message, refs);
                continue;
            }
            let Some(o) = outcomes(&mut b, p) else { continue };
            if !o.applies.is_sat() {
                let message = format!("`{id}` never applies: its WHERE filters can never all hold");
                warn(&mut raw, FindingKind::DeadPolicy, &[p], &[p], message, src(p, true, false));
                continue;
            }
            if !p.check.is_empty() {
                if !o.pass.is_sat() {
                    let message = format!(
                        "`{id}` can never pass: whenever it applies, its requirements fail{}, so ON PASS {} is unreachable",
                        if o.missing.is_sat() || o.error.is_sat() { " or fault" } else { "" },
                        out.render(&p.case.pass)
                    );
                    warn(&mut raw, FindingKind::NeverPasses, &[p], &[p], message, src(p, true, true));
                } else if !o.fail.is_sat() && !o.missing.is_sat() && !o.error.is_sat() {
                    let message = format!("`{id}` can never fail: whenever it applies, its requirements hold");
                    warn(&mut raw, FindingKind::NeverFails, &[p], &[p], message, src(p, true, true));
                }
                if p.case.pass == p.case.fail {
                    let message = format!(
                        "`{id}` decides {} on both PASS and FAIL, so its requirements never change the decision",
                        out.render(&p.case.pass)
                    );
                    warn(&mut raw, FindingKind::OutcomeIgnored, &[p], &[p], message, sources.effects(id));
                }
            }
            live.push((p, o));
        }

        // Covered rules. When two cover each other, the later one is
        // reported as covered by the earlier.
        let vars = &b.vars;
        let mut covered: Vec<(usize, usize, usize)> = Vec::new(); // (covered, by, finding)
        for (j, (pb, ob)) in live.iter().enumerate() {
            let by = live.iter().enumerate().find_map(|(i, (pa, oa))| {
                if i == j {
                    return None;
                }
                let values = covers(&out, vars, (pa, oa), (pb, ob))?;
                let mutual = covers(&out, vars, (pb, ob), (pa, oa)).is_some();
                (!mutual || i < j).then_some((i, values))
            });
            let Some((i, values)) = by else { continue };
            let pa = live[i].0;
            let names: Vec<String> = values.iter().map(|d| out.render(d)).collect();
            let message = format!(
                "`{}` never changes the decision: whenever it applies, `{}` already decides {}",
                pb.id,
                pa.id,
                names.join(" or ")
            );
            let mut refs = src(pb, true, true);
            refs.extend(src(pa, true, true));
            let f = warn(&mut raw, FindingKind::CoveredPolicy, &[pb], &[pb, pa], message, refs);
            covered.push((j, i, f));
        }

        // Conflicts between rules that can each pass. A conflict that the
        // coverage of one rule by the other explains is a note under it.
        for (i, (pa, oa)) in live.iter().enumerate() {
            for (k, (pc, oc)) in live.iter().enumerate().skip(i + 1) {
                if pa.check.is_empty() || pc.check.is_empty() || !oa.pass.is_sat() || !oc.pass.is_sat() {
                    continue;
                }
                let Some(both_apply) = oa.applies.and(vars, &oc.applies) else { continue };
                let Some(both_pass) = oa.pass.and(vars, &oc.pass) else { continue };
                if !both_apply.is_sat() || both_pass.is_sat() {
                    continue;
                }
                let message = format!(
                    "`{}` and `{}` can never both pass: whenever both apply, at least one of them fails",
                    pa.id, pc.id
                );
                let mut refs = src(pa, true, true);
                refs.extend(src(pc, true, true));
                let explained = covered.iter().find(|(c, by, _)| (*c, *by) == (k, i) || (*c, *by) == (i, k));
                let subject: Vec<&Rule> = match explained {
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
    raw.extend(super::lint::lint(program, &sources));
    CheckReport { format: CHECK_FORMAT, findings: group(program, raw) }
}

/// One problem per subject: its most severe finding is the headline, the rest
/// are notes. Problems are ordered by tier, then by where their first policy
/// appears in the bundle; notes by tier, then as found.
fn group(program: &CoreProgram, raw: Vec<Raw>) -> Vec<Finding> {
    let position = |id: &str| program.rules.iter().position(|p| p.id == id).unwrap_or(usize::MAX);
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
