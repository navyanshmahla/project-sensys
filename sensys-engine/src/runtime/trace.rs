//! Batch mode: replay recorded events and report what the program decided.
//!
//! A trace is JSON Lines: one tool event per line (`core_ir::io`), in the
//! order it was recorded. An event's `run_id` names its session; events
//! without one share the session `""`. Sessions may interleave. A proposed
//! event (or one without `status`) is decided. Any other event is appended
//! to its session's history, and decided first when the program has a rule
//! for its kind (a returned result, a message). Blank lines are skipped.

use super::{reason_json, Runtime};
use crate::core_ir::io::EventError;
use crate::core_ir::tools::ToolStatus;
use serde::Serialize;
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead;

/// Where an event came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Location {
    pub trace: String,
    pub line: usize,
    pub session: String,
    pub step: Option<u64>,
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RuleReport {
    pub id: String,
    pub not_applicable: usize,
    pub pass: usize,
    pub fail: usize,
    pub missing: usize,
    pub error: usize,
    /// How often this rule's value was the final value of its output.
    pub deciding: usize,
    /// The first decisions where it failed or faulted.
    pub examples: Vec<Example>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Example {
    #[serde(flatten)]
    pub at: Location,
    pub outcome: String,
}

/// An event that was not decided by the rules, or not stored.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Refused {
    #[serde(flatten)]
    pub at: Location,
    pub reasons: Vec<Json>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TraceReport {
    pub events: usize,
    pub sessions: usize,
    /// Proposals whose rules ran.
    pub decided: usize,
    /// Proposals that were malformed: no rule ran.
    pub malformed: usize,
    /// Completed and failed events stored.
    pub appended: usize,
    /// Completed and failed events refused.
    pub rejected: usize,
    /// Decisions where the rules that applied did not agree.
    pub conflicts: usize,
    /// For each output, how often each value was the result.
    pub outputs: BTreeMap<String, BTreeMap<String, usize>>,
    pub rules: Vec<RuleReport>,
    /// The first malformed proposals and rejected events.
    pub malformed_examples: Vec<Refused>,
    pub rejected_examples: Vec<Refused>,
    #[serde(skip)]
    seen: BTreeSet<String>,
    #[serde(skip)]
    max_examples: usize,
}

impl TraceReport {
    /// A report that keeps at most `max_examples` examples of each kind.
    pub fn new(max_examples: usize) -> Self {
        Self { max_examples, ..Self::default() }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("reports serialize")
    }

    pub fn render_text(&self) -> String {
        let mut out = format!(
            "{} events, {} sessions: {} decided, {} malformed, {} appended, {} rejected\n",
            self.events, self.sessions, self.decided, self.malformed, self.appended, self.rejected
        );
        for (output, values) in &self.outputs {
            let counts: Vec<String> = values.iter().map(|(v, n)| format!("{v} {n}")).collect();
            out.push_str(&format!("{output}: {}\n", counts.join(", ")));
        }
        if self.conflicts > 0 {
            out.push_str(&format!("{} decisions had rules that disagreed\n", self.conflicts));
        }
        let width = self.rules.iter().map(|r| r.id.len()).max().unwrap_or(0).max(4);
        out.push_str(&format!(
            "\n{:width$}  {:>7} {:>7} {:>7} {:>7} {:>7} {:>8}\n",
            "rule", "n/a", "pass", "fail", "missing", "error", "deciding"
        ));
        for r in &self.rules {
            out.push_str(&format!(
                "{:width$}  {:>7} {:>7} {:>7} {:>7} {:>7} {:>8}\n",
                r.id, r.not_applicable, r.pass, r.fail, r.missing, r.error, r.deciding
            ));
        }
        let place = |at: &Location| {
            let mut text = format!("{}:{}", at.trace, at.line);
            if !at.session.is_empty() {
                text.push_str(&format!(" session {}", at.session));
            }
            if let Some(step) = at.step {
                text.push_str(&format!(" step {step}"));
            }
            text
        };
        for r in self.rules.iter().filter(|r| !r.examples.is_empty()) {
            out.push_str(&format!("\n{} did not pass, first at:\n", r.id));
            for e in &r.examples {
                out.push_str(&format!("  {} ({})\n", place(&e.at), e.outcome));
            }
        }
        for (title, list) in [
            ("malformed proposals", &self.malformed_examples),
            ("rejected events", &self.rejected_examples),
        ] {
            if !list.is_empty() {
                out.push_str(&format!("\n{title}, first at:\n"));
            }
            for refused in list {
                let reasons: Vec<&str> =
                    refused.reasons.iter().filter_map(|r| r["message"].as_str()).collect();
                out.push_str(&format!("  {}: {}\n", place(&refused.at), reasons.join("; ")));
            }
        }
        out
    }

    fn rule(&mut self, id: &str) -> &mut RuleReport {
        match self.rules.iter().position(|r| r.id == id) {
            Some(i) => &mut self.rules[i],
            None => {
                self.rules.push(RuleReport { id: id.into(), ..RuleReport::default() });
                self.rules.last_mut().expect("just pushed")
            }
        }
    }
}

impl Runtime {
    /// Replays one trace into `report`. `name` labels its lines. A line that
    /// is not an event (bad JSON, a broken envelope) is an error naming it.
    pub fn replay(
        &mut self,
        name: &str,
        reader: impl BufRead,
        report: &mut TraceReport,
    ) -> Result<(), String> {
        if report.rules.is_empty() {
            for rule in &self.cx.program.rules {
                report.rule(&rule.id);
            }
        }
        for (index, line) in reader.lines().enumerate() {
            let line = line.map_err(|e| format!("{name}: {e}"))?;
            if line.trim().is_empty() {
                continue;
            }
            let at = |text: String| format!("{name}:{}: {text}", index + 1);
            let event: Json = serde_json::from_str(&line).map_err(|e| at(e.to_string()))?;
            let session = event["run_id"].as_str().unwrap_or("").to_string();
            let location = Location {
                trace: name.into(),
                line: index + 1,
                session: session.clone(),
                step: event["step"].as_u64(),
                tool_call_id: event["tool_call_id"].as_str().or(event["id"].as_str()).map(String::from),
            };
            report.events += 1;
            if report.seen.insert(session.clone()) {
                report.sessions += 1;
            }
            let kind = match (event["kind"].as_str(), event["status"].as_str()) {
                (Some(kind), _) => kind,
                (None, None | Some("proposed")) => ToolStatus::Proposed.kind(),
                (None, Some("completed")) => ToolStatus::Completed.kind(),
                (None, Some(_)) => ToolStatus::Failed.kind(),
            };
            let proposal = kind == ToolStatus::Proposed.kind();
            if proposal || self.cx.program.rules.iter().any(|r| r.trigger.kind == kind) {
                let decision = self.decide_json(&session, &event).map_err(|e| at(first_message(&e)))?;
                record(report, location.clone(), &decision);
            }
            if !proposal {
                match self.append_json(&session, &event) {
                    Ok(()) => report.appended += 1,
                    Err(EventError::Envelope(text)) => return Err(at(text)),
                    Err(EventError::Malformed(reasons)) => {
                        report.rejected += 1;
                        if report.rejected_examples.len() < report.max_examples {
                            report.rejected_examples.push(Refused {
                                at: location,
                                reasons: reasons.iter().map(reason_json).collect(),
                            });
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn record(report: &mut TraceReport, at: Location, decision: &Json) {
    let reasons = decision["malformed"].as_array().cloned().unwrap_or_default();
    if !reasons.is_empty() {
        report.malformed += 1;
        if report.malformed_examples.len() < report.max_examples {
            report.malformed_examples.push(Refused { at: at.clone(), reasons });
        }
    } else {
        report.decided += 1;
    }
    let mut conflict = false;
    let explained = decision["explanation"]["outputs"].as_object();
    for (output, o) in explained.into_iter().flatten() {
        let value = match &o["value"] {
            Json::String(s) => s.clone(),
            other => other.to_string(),
        };
        *report.outputs.entry(output.clone()).or_default().entry(value).or_default() += 1;
        conflict |= o["conflict"] == json!(true);
        for id in o["deciding"].as_array().into_iter().flatten().filter_map(Json::as_str) {
            report.rule(id).deciding += 1;
        }
    }
    report.conflicts += usize::from(conflict);
    if decision["malformed"] != json!([]) {
        return; // No rule ran; their `error` outcomes say nothing about them.
    }
    let max = report.max_examples;
    for r in decision["rules"].as_array().into_iter().flatten() {
        let outcome = r["outcome"].as_str().unwrap_or("error");
        let rule = report.rule(r["id"].as_str().unwrap_or(""));
        match outcome {
            "not_applicable" => rule.not_applicable += 1,
            "pass" => rule.pass += 1,
            "fail" => rule.fail += 1,
            "missing" => rule.missing += 1,
            _ => rule.error += 1,
        }
        if !matches!(outcome, "not_applicable" | "pass") && rule.examples.len() < max {
            rule.examples.push(Example { at: at.clone(), outcome: outcome.into() });
        }
    }
}

/// The first message of an API error list.
fn first_message(errors: &str) -> String {
    serde_json::from_str::<Json>(errors)
        .ok()
        .and_then(|e| e[0]["message"].as_str().map(String::from))
        .unwrap_or_else(|| errors.to_string())
}
