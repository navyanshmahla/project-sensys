use super::{
    analysis::{analyze, ProgramAnalysis},
    incremental::{prepare, IncrementalPreparation},
    rewrite::{self, RuleId},
};
use crate::logical_plan::ir::LogicalProgramPlan;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, VecDeque};
use std::fmt;

/// How the optimizer explores rule applications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SearchMode {
    /// Apply the rules in their canonical order until a full round changes
    /// nothing. The fixed point is relative to this rule order, not globally optimal.
    FixedPoint,
    /// Breadth-first enumeration of every distinct plan reachable by rule
    /// applications. Experimental: it exists to inspect intermediate plans,
    /// not to pick between them.
    Explore,
}

#[derive(Debug, Clone)]
pub(crate) struct OptimizerOptions {
    pub mode: SearchMode,
    pub max_rule_attempts: usize,
    /// Fixed-point limit per accepted plan, not retained bytes or runtime state.
    pub max_plan_expressions: usize,
    /// Exploration-only cumulative limits.
    pub max_memo_expressions: usize,
    pub max_alternatives: usize,
    /// Rules in application order. The default order normalizes and prunes
    /// first and prefers sharing after pruning. Other orders may reach different fixed points.
    pub rules: Vec<RuleId>,
}

impl Default for OptimizerOptions {
    fn default() -> Self {
        Self {
            mode: SearchMode::FixedPoint,
            max_rule_attempts: 10_000,
            max_plan_expressions: 4096,
            max_memo_expressions: 4096,
            max_alternatives: 64,
            rules: rewrite::RULES.to_vec(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OptimizeError(pub String);
impl fmt::Display for OptimizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for OptimizeError {}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct OptimizationResult {
    /// Fixed point: baseline and last accepted plan. Explore: unranked candidates.
    pub alternatives: Vec<PlanAlternative>,
    pub report: OptimizationReport,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PlanAlternative {
    pub plan: LogicalProgramPlan,
    pub analysis: ProgramAnalysis,
    pub incremental: IncrementalPreparation,
    pub rules: Vec<RuleId>,
    pub baseline: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct OptimizationReport {
    pub attempts: usize,
    pub memo_expressions: usize,
    pub memo_candidates: usize,
    pub truncated: bool,
    pub applications: Vec<RuleApplication>,
    pub rewrite_steps: Vec<RewriteStep>,
    pub no_change_counts: Vec<(RuleId, usize)>,
    /// Guard contracts explain what eligibility means for each no-change counter.
    pub rule_preconditions: Vec<(RuleId, &'static str)>,
    pub mode: SearchMode,
    pub termination: Termination,
    pub limits_reached: Vec<SearchLimit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Termination {
    Converged,
    BudgetExceeded,
    CycleDetected,
    ExplorationComplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SearchLimit {
    RuleAttempts,
    PlanExpressions,
    MemoExpressions,
    Alternatives,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RewriteStep {
    pub ordinal: usize,
    pub round: usize,
    pub rule: RuleId,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RuleApplication {
    pub from_candidate: usize,
    pub to_candidate: usize,
    pub rule: RuleId,
}

pub(crate) fn optimize(
    program: &LogicalProgramPlan,
    options: &OptimizerOptions,
) -> Result<OptimizationResult, OptimizeError> {
    if match options.mode {
        SearchMode::FixedPoint => options.max_plan_expressions == 0,
        SearchMode::Explore => options.max_alternatives == 0 || options.max_memo_expressions == 0,
    } {
        return Err(OptimizeError(
            "active mode's expression and alternative limits must be positive".into(),
        ));
    }
    let analysis = analyze(program).map_err(OptimizeError)?;
    let baseline = PlanAlternative {
        plan: program.clone(),
        incremental: prepare(program, &analysis),
        analysis,
        rules: vec![],
        baseline: true,
    };
    match options.mode {
        SearchMode::FixedPoint => fixed_point(baseline, options, rewrite::apply),
        SearchMode::Explore => explore(baseline, options),
    }
}

fn new_report(options: &OptimizerOptions, program: &LogicalProgramPlan) -> OptimizationReport {
    let expression_count = expression_count(program);
    OptimizationReport {
        attempts: 0,
        memo_expressions: expression_count,
        memo_candidates: 1,
        truncated: false,
        applications: vec![],
        rewrite_steps: vec![],
        no_change_counts: options.rules.iter().map(|r| (*r, 0)).collect(),
        rule_preconditions: options
            .rules
            .iter()
            .map(|r| (*r, rewrite::precondition(*r)))
            .collect(),
        mode: options.mode,
        termination: match options.mode {
            SearchMode::FixedPoint => Termination::Converged,
            SearchMode::Explore => Termination::ExplorationComplete,
        },
        limits_reached: vec![],
    }
}

fn stop_for_budget(report: &mut OptimizationReport, limit: SearchLimit) {
    report.truncated = true;
    report.termination = Termination::BudgetExceeded;
    report.limits_reached.push(limit);
}

/// Applies the rules in order, round after round, until a full round changes
/// nothing, or a limit/cycle stops work. The callback also permits controlled
/// cycle and growth regressions without adding artificial production rules.
fn fixed_point(
    baseline: PlanAlternative,
    options: &OptimizerOptions,
    mut apply: impl FnMut(&LogicalProgramPlan, RuleId) -> Result<Option<LogicalProgramPlan>, String>,
) -> Result<OptimizationResult, OptimizeError> {
    let mut report = new_report(options, &baseline.plan);
    let mut current = baseline.plan.clone();
    let mut applied = Vec::new();
    let mut seen = BTreeSet::new();
    let mut round = 0;
    if expression_count(&current) > options.max_plan_expressions {
        stop_for_budget(&mut report, SearchLimit::PlanExpressions);
        return Ok(OptimizationResult {
            alternatives: vec![baseline],
            report,
        });
    }
    'rounds: loop {
        let mut changed = false;
        for (rule_index, rule) in options.rules.iter().enumerate() {
            // A rule may rewrite one site per application; repeat it until it rests.
            loop {
                if report.attempts >= options.max_rule_attempts {
                    stop_for_budget(&mut report, SearchLimit::RuleAttempts);
                    break 'rounds;
                }
                // Rule position is part of the state: revisiting a plan at another
                // rule is not itself a cycle. Fingerprints bound retained bookkeeping.
                let fingerprint: [u8; 32] = Sha256::digest(key(&current)?).into();
                report.attempts += 1;
                let next = apply(&current, *rule).map_err(OptimizeError)?;
                let Some(next) = next.filter(|next| *next != current) else {
                    report.no_change_counts[rule_index].1 += 1;
                    break;
                };
                if !seen.insert((rule_index, fingerprint)) {
                    report.truncated = true;
                    report.termination = Termination::CycleDetected;
                    break 'rounds;
                }
                analyze(&next).map_err(|e| {
                    OptimizeError(format!("rule {rule:?} generated invalid plan: {e}"))
                })?;
                if expression_count(&next) > options.max_plan_expressions {
                    stop_for_budget(&mut report, SearchLimit::PlanExpressions);
                    break 'rounds;
                }
                report.rewrite_steps.push(RewriteStep {
                    ordinal: applied.len(),
                    round,
                    rule: *rule,
                });
                applied.push(*rule);
                current = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
        round += 1;
    }

    let mut alternatives = vec![baseline];
    if current != alternatives[0].plan {
        let analysis = analyze(&current).map_err(OptimizeError)?;
        report.memo_expressions = report
            .memo_expressions
            .saturating_add(expression_count(&current));
        alternatives.push(PlanAlternative {
            incremental: prepare(&current, &analysis),
            analysis,
            plan: current,
            rules: applied,
            baseline: false,
        });
    }
    report.memo_candidates = alternatives.len();
    Ok(OptimizationResult {
        alternatives,
        report,
    })
}

fn explore(
    baseline: PlanAlternative,
    options: &OptimizerOptions,
) -> Result<OptimizationResult, OptimizeError> {
    let program = &baseline.plan.clone();
    // Whole-program memo entries preserve correlated bindings and lazy evaluation context.
    // Local rule matching remains operator-based; extraction never mixes contexts.
    let mut memo = vec![baseline];
    let mut seen = BTreeSet::from([key(program)?]);
    let mut queue = VecDeque::from([0usize]);
    let mut expression_count = expression_count(program);
    let mut report = new_report(options, program);
    if expression_count > options.max_memo_expressions {
        stop_for_budget(&mut report, SearchLimit::MemoExpressions);
        return Ok(OptimizationResult {
            alternatives: memo,
            report,
        });
    }
    'search: while let Some(index) = queue.pop_front() {
        for (rule_index, rule) in options.rules.iter().enumerate() {
            if report.attempts >= options.max_rule_attempts {
                stop_for_budget(&mut report, SearchLimit::RuleAttempts);
                break 'search;
            }
            report.attempts += 1;
            let Some(next) = rewrite::apply(&memo[index].plan, *rule).map_err(OptimizeError)?
            else {
                report.no_change_counts[rule_index].1 += 1;
                continue;
            };
            let analysis = analyze(&next)
                .map_err(|e| OptimizeError(format!("rule {rule:?} generated invalid plan: {e}")))?;
            if !seen.insert(key(&next)?) {
                continue;
            }
            if memo.len() >= options.max_alternatives {
                stop_for_budget(&mut report, SearchLimit::Alternatives);
                break 'search;
            }
            let size = self::expression_count(&next);
            if expression_count.saturating_add(size) > options.max_memo_expressions {
                stop_for_budget(&mut report, SearchLimit::MemoExpressions);
                break 'search;
            }
            expression_count += size;
            let to = memo.len();
            let mut rules = memo[index].rules.clone();
            rules.push(*rule);
            memo.push(PlanAlternative {
                incremental: prepare(&next, &analysis),
                analysis,
                plan: next,
                rules,
                baseline: false,
            });
            report.applications.push(RuleApplication {
                from_candidate: index,
                to_candidate: to,
                rule: *rule,
            });
            queue.push_back(to);
        }
    }
    report.memo_expressions = expression_count;
    report.memo_candidates = memo.len();
    Ok(OptimizationResult {
        alternatives: memo,
        report,
    })
}

fn key(program: &LogicalProgramPlan) -> Result<Vec<u8>, OptimizeError> {
    serde_json::to_vec(program).map_err(|e| OptimizeError(e.to_string()))
}

fn expression_count(program: &LogicalProgramPlan) -> usize {
    let mut count = 0usize;
    for policy in &program.bundle.policies {
        count = count.saturating_add(policy.nodes.len());
        let mut policy = policy.clone();
        super::walk::all_expressions(&mut policy, &mut |e| {
            super::walk::visit_expr(e, &mut |_| count = count.saturating_add(1))
        });
    }
    count.max(1)
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
