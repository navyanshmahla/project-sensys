//! Per-tool questions and the solver driver.
use super::bindings::approx::Approx;
use super::bindings::bounded::{Bounded, History};
use super::expr::{Bindings, Ex};
use super::policy::{final_decision, policy, PolicySyms, ERROR, FAIL, MISSING, NONE};
use super::report::{Answer, CheckReport, Example, Finding, FindingKind, Question, QuestionResult, CHECK_FORMAT};
use super::symbols::{environment, proposed_event, ArrKind, Encoder, EventSyms, Node};
use super::val::{model_bool, model_int, Concrete};
use super::CheckOptions;
use crate::policy_ir::{CompiledPolicyProgramIr, PolicyRuleIr, ToolSchemaIr};
use num_bigint::BigInt;
use std::collections::BTreeSet;
use serde_json::{json, Map, Value as Json};
use z3::ast::{Bool, Int};
use z3::{Model, Params, SatResult, Solver};

/// One encoding of a tool's policies: proof mode (bindings over-approximated)
/// or bounded mode (bindings exact over a bounded history).
pub(crate) struct Encoding {
    pub event: EventSyms,
    pub env: Node,
    pub history: Option<History>,
    pub policies: Vec<PolicySyms>,
    pub final_: Int,
    /// Why the event/environment encoding approximates.
    pub shared_approx: Vec<String>,
    /// Why each policy's encoding approximates.
    pub policy_approx: Vec<Vec<String>>,
    facts: Vec<Bool>,
}

impl Encoding {
    /// Approximations behind the given policies (all when `None`).
    pub fn approximated(&self, policy: Option<usize>) -> Vec<String> {
        let per: Vec<&Vec<String>> = match policy {
            Some(i) => vec![&self.policy_approx[i]],
            None => self.policy_approx.iter().collect(),
        };
        let all: BTreeSet<String> = self.shared_approx.iter().chain(per.into_iter().flatten()).cloned().collect();
        all.into_iter().collect()
    }

    pub fn solver(&self, options: &CheckOptions) -> Solver {
        let solver = Solver::new();
        let mut params = Params::new();
        params.set_u32("timeout", options.timeout_ms);
        solver.set_params(&params).expect("solver params");
        for f in &self.facts {
            solver.assert(f);
        }
        solver
    }

    /// The model's proposal, environment and history, as JSON.
    fn example(&self, enc: &Encoder, model: &Model, confirmed: bool) -> Example {
        let mut history: Vec<(BigInt, Json)> = Vec::new();
        for (_, _, slots) in self.history.iter().flat_map(|h| h.streams()) {
            for slot in slots.iter().filter(|s| model_bool(model, &s.active)) {
                history.push((model_int(model, &slot.row.step), node_json(enc, model, &slot.row.node)));
            }
        }
        history.sort_by(|a, b| a.0.cmp(&b.0));
        Example {
            event: node_json(enc, model, &self.event.node),
            environment: node_json(enc, model, &self.env),
            history: history.into_iter().map(|(_, row)| row).collect(),
            confirmed,
        }
    }
}

/// Encodes `policies` (all triggered by `tool`); `slots` selects bounded mode.
pub(crate) fn encode(
    enc: &Encoder,
    tool: &ToolSchemaIr,
    policies: &[&PolicyRuleIr],
    slots: Option<usize>,
) -> Encoding {
    enc.slots.set(slots);
    enc.approx.borrow_mut().clear();
    let first_fact = enc.facts.borrow().len();
    let event = proposed_event(enc, tool);
    let env = environment(enc);
    let history = slots.map(|k| History::new(event.step.clone(), event.time.clone(), k));
    let shared_approx = enc.approx.borrow().iter().cloned().collect();
    let mut policy_approx = Vec::new();
    let syms: Vec<PolicySyms> = policies
        .iter()
        .map(|p| {
            enc.approx.borrow_mut().clear();
            let approx = Approx::new(&p.bindings);
            let bounded = history.as_ref().map(|h| Bounded::new(h, &p.bindings));
            let bindings: &dyn Bindings = match &bounded {
                Some(b) => b,
                None => &approx,
            };
            let ex = Ex { enc, event: &event.node, env: &env, bindings };
            let syms = policy(&ex, p);
            policy_approx.push(enc.approx.borrow().iter().cloned().collect());
            syms
        })
        .collect();
    let final_ = final_decision(syms.iter().map(|s| &s.decision), enc.program.runtime.unmatched_tool);
    let facts = enc.facts.borrow()[first_fact..].to_vec();
    enc.slots.set(None);
    Encoding { event, env, history, policies: syms, final_, shared_approx, policy_approx, facts }
}

pub(crate) fn check_program(program: &CompiledPolicyProgramIr, options: &CheckOptions) -> CheckReport {
    let enc = Encoder::new(program);
    let mut report = CheckReport {
        format: CHECK_FORMAT,
        findings: Vec::new(),
        results: Vec::new(),
        unmatched_tools: Vec::new(),
    };
    for tool in &program.tool_registry {
        let policies: Vec<&PolicyRuleIr> =
            program.bundle.policies.iter().filter(|p| p.trigger.tool == tool.name).collect();
        if policies.is_empty() {
            report.unmatched_tools.push(tool.name.clone());
            continue;
        }
        let proof = encode(&enc, tool, &policies, None);
        let bounded = encode(&enc, tool, &policies, Some(options.max_rows));
        let (proof_solver, bounded_solver) = (proof.solver(options), bounded.solver(options));

        // `no` from the proof encoding is final. A `yes` is confirmed by a
        // bounded model when one exists and that encoding is exact.
        // `subject`: the policy the question is about; `scope`: the policies
        // the goal depends on (`None`: all).
        let ask = |question: Question,
                   subject: Option<usize>,
                   scope: Option<usize>,
                   goal: &dyn Fn(&Encoding) -> Bool|
         -> QuestionResult {
            let policy = subject.map(|i| policies[i].policy_id.as_str());
            let bounded_approx = bounded.approximated(scope);
            proof_solver.push();
            proof_solver.assert(&goal(&proof));
            // Why a `yes` is unconfirmed: the bounded encoding's
            // approximations, or no example within the row bound.
            let mut approximated = Vec::new();
            let (answer, example, reason) = match proof_solver.check() {
                SatResult::Unsat => (Answer::No, None, None),
                SatResult::Unknown => (Answer::Unknown, None, proof_solver.get_reason_unknown()),
                SatResult::Sat => {
                    bounded_solver.push();
                    bounded_solver.assert(&goal(&bounded));
                    let example = match bounded_solver.check() {
                        SatResult::Sat => {
                            let model = bounded_solver.get_model().expect("model");
                            approximated = bounded_approx;
                            bounded.example(&enc, &model, approximated.is_empty())
                        }
                        _ => {
                            let model = proof_solver.get_model().expect("model");
                            approximated = proof.approximated(scope);
                            approximated.push(format!(
                                "no example with at most {} history rows per stream",
                                options.max_rows
                            ));
                            proof.example(&enc, &model, false)
                        }
                    };
                    bounded_solver.pop(1).expect("pop");
                    (Answer::Yes, Some(example), None)
                }
            };
            proof_solver.pop(1).expect("pop");
            QuestionResult {
                tool: tool.name.clone(),
                policy: policy.map(str::to_string),
                question,
                answer,
                example,
                approximated,
                reason_unknown: reason,
            }
        };

        let r = ask(Question::CanAllow, None, None, &|e| e.final_.eq(Int::from_i64(0)));
        if r.answer == Answer::No {
            report.findings.push(Finding {
                kind: FindingKind::NeverAllowed,
                tool: tool.name.clone(),
                policy: None,
                message: "no proposal can ever be allowed, for any history or environment".into(),
            });
        }
        report.results.push(r);

        for (i, p) in policies.iter().enumerate() {
            let id = Some(p.policy_id.as_str());
            let applies =
                ask(Question::PolicyApplies, Some(i), Some(i), &|e| e.policies[i].decision.eq(Int::from_i64(NONE)).not());
            let dead = applies.answer == Answer::No;
            report.results.push(applies);
            if dead {
                report.findings.push(Finding {
                    kind: FindingKind::DeadPolicy,
                    tool: tool.name.clone(),
                    policy: id.map(str::to_string),
                    message: "its trigger can never match".into(),
                });
                continue;
            }
            let can_fail = ask(Question::PolicyCanFail, Some(i), Some(i), &|e| {
                let outcome = &e.policies[i].outcome;
                Bool::or(&[FAIL, MISSING, ERROR].map(|o| outcome.eq(Int::from_i64(o))))
            });
            if can_fail.answer == Answer::No {
                report.findings.push(Finding {
                    kind: FindingKind::NeverFails,
                    tool: tool.name.clone(),
                    policy: id.map(str::to_string),
                    message: "it always passes when it applies".into(),
                });
            }
            report.results.push(can_fail);
            let matters = ask(Question::PolicyMatters, Some(i), None, &|e| {
                let others = e.policies.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, s)| &s.decision);
                e.final_.eq(final_decision(others, program.runtime.unmatched_tool)).not()
            });
            if matters.answer == Answer::No {
                report.findings.push(Finding {
                    kind: FindingKind::ShadowedPolicy,
                    tool: tool.name.clone(),
                    policy: id.map(str::to_string),
                    message: "it never changes the final decision".into(),
                });
            }
            report.results.push(matters);
        }
    }
    report
}

/// A model's view of a value tree, omitting absent optional fields.
fn node_json(enc: &Encoder, model: &Model, node: &Node) -> Json {
    match node {
        Node::Leaf(v) => {
            if model_bool(model, &v.missing) {
                return json!({"fault": "missing"});
            }
            if model_bool(model, &v.error) {
                return json!({"fault": "error"});
            }
            enc.vals.decode(model, &v.v).to_json()
        }
        Node::Arr(a) => match &a.kind {
            ArrKind::Items(items) => Json::Array(
                items
                    .iter()
                    .filter(|i| model_bool(model, &i.active))
                    .map(|i| enc.vals.decode(model, &i.v.v).to_json())
                    .collect(),
            ),
            ArrKind::Opaque { nonempty, .. } => {
                json!({"array": if model_bool(model, nonempty) { "non-empty" } else { "empty" }})
            }
        },
        Node::Rec { fields, .. } => {
            let mut out = Map::new();
            for (k, child) in fields {
                let present = match child {
                    Node::Leaf(v) => !matches!(
                        enc.vals.decode(model, &v.v),
                        Concrete::Missing
                    ) || model_bool(model, &v.missing) || model_bool(model, &v.error),
                    Node::Arr(a) => model_bool(model, &a.present),
                    Node::Rec { present, .. } => model_bool(model, present),
                };
                if present {
                    out.insert(k.clone(), node_json(enc, model, child));
                }
            }
            Json::Object(out)
        }
    }
}
