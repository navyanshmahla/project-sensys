//! Check results and their text rendering.
use serde::Serialize;

pub const CHECK_FORMAT: &str = "sensys.check.v1";

/// A question asked about one tool's policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// Can the final decision for this tool be ALLOW?
    CanAllow,
    /// Can this policy apply (its trigger match)?
    PolicyApplies,
    /// Can this policy produce FAIL, MISSING or ERROR?
    PolicyCanFail,
    /// Can this policy change the final decision?
    PolicyMatters,
}

/// `no` is a proof over every history and environment; `yes` comes with an example.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Yes,
    No,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct Example {
    pub event: serde_json::Value,
    pub environment: serde_json::Value,
    /// Earlier events, oldest first (empty when unknown or not needed).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<serde_json::Value>,
    /// False when the encoding was approximated, so the example may not be
    /// reproducible by a real history.
    pub confirmed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuestionResult {
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    pub question: Question,
    pub answer: Answer,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example: Option<Example>,
    /// Why the encoding over-approximates (empty when exact).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub approximated: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_unknown: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// No proposal of the tool can ever be allowed.
    NeverAllowed,
    /// The policy's trigger can never match.
    DeadPolicy,
    /// The policy always passes when it applies.
    NeverFails,
    /// The policy never changes the final decision.
    ShadowedPolicy,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub format: &'static str,
    pub findings: Vec<Finding>,
    pub results: Vec<QuestionResult>,
    /// Tools no policy triggers on; RUNTIME.UNMATCHED_TOOL decides them.
    pub unmatched_tools: Vec<String>,
}

impl CheckReport {
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        if self.findings.is_empty() {
            out.push_str("No conflicts found.\n");
        }
        for f in &self.findings {
            let label = match f.kind {
                FindingKind::NeverAllowed => "never-allowed",
                FindingKind::DeadPolicy => "dead-policy",
                FindingKind::NeverFails => "never-fails",
                FindingKind::ShadowedPolicy => "shadowed-policy",
            };
            let subject = match &f.policy {
                Some(p) => format!("{} / {p}", f.tool),
                None => f.tool.clone(),
            };
            out.push_str(&format!("{label}: {subject}: {}\n", f.message));
        }
        let undecided: Vec<_> = self.results.iter().filter(|r| r.answer == Answer::Unknown).collect();
        if !undecided.is_empty() {
            out.push_str("\nCould not decide:\n");
            for r in undecided {
                let subject = r.policy.as_deref().map(|p| format!(" / {p}")).unwrap_or_default();
                out.push_str(&format!(
                    "  {:?} for {}{}{}\n",
                    r.question,
                    r.tool,
                    subject,
                    r.reason_unknown.as_deref().map(|s| format!(" ({s})")).unwrap_or_default()
                ));
            }
        }
        let approximated: std::collections::BTreeSet<_> =
            self.results.iter().flat_map(|r| r.approximated.iter()).collect();
        if !approximated.is_empty() {
            out.push_str("\nApproximated (proofs still hold; examples may not be reproducible):\n");
            for a in approximated {
                out.push_str(&format!("  {a}\n"));
            }
        }
        if !self.unmatched_tools.is_empty() {
            out.push_str(&format!(
                "\nTools without policies (decided by RUNTIME.UNMATCHED_TOOL): {}\n",
                self.unmatched_tools.join(", ")
            ));
        }
        out
    }
}
