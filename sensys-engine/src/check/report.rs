//! Check findings, grouped into problems, and their text rendering.
use serde::Serialize;

pub const CHECK_FORMAT: &str = "sensys.check.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// The trigger can never match, so the policy never applies.
    DeadPolicy,
    /// Identical to an earlier policy.
    DuplicatePolicy,
    /// Whenever the policy applies, another policy already decides something
    /// at least as severe, so this one never changes the decision.
    CoveredPolicy,
    /// Whenever the policy applies, a requirement fails or faults.
    NeverPasses,
    /// Two policies can both apply, but whenever they do, one fails.
    ConflictingPolicies,
    /// Whenever the policy applies, every requirement holds.
    NeverFails,
    /// `ON PASS` and `ON FAIL` give the same decision.
    OutcomeIgnored,
    /// No policy mentions a tool and `RUNTIME.UNMATCHED_TOOL` is ALLOW.
    UnguardedTool,
    /// `agent_id` is compared with an ID that `AGENTS` does not list.
    UnknownAgent,
    /// A `LET` binding is never read.
    UnusedBinding,
}

impl FindingKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::DeadPolicy => "dead-policy",
            Self::DuplicatePolicy => "duplicate-policy",
            Self::CoveredPolicy => "covered-policy",
            Self::NeverPasses => "never-passes",
            Self::ConflictingPolicies => "conflicting-policies",
            Self::NeverFails => "never-fails",
            Self::OutcomeIgnored => "outcome-ignored",
            Self::UnguardedTool => "unguarded-tool",
            Self::UnknownAgent => "unknown-agent",
            Self::UnusedBinding => "unused-binding",
        }
    }

    /// How much the finding matters; the most severe finding of a problem is
    /// its headline. 1: the policy does nothing. 2: it contradicts itself or
    /// another policy. 3: part of it is redundant.
    pub fn tier(self) -> u8 {
        match self {
            Self::DeadPolicy | Self::DuplicatePolicy | Self::CoveredPolicy | Self::UnguardedTool => 1,
            Self::NeverPasses | Self::ConflictingPolicies | Self::UnknownAgent => 2,
            Self::NeverFails | Self::OutcomeIgnored | Self::UnusedBinding => 3,
        }
    }
}

/// A source excerpt behind a finding (only when checked from source).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceRef {
    pub policy: String,
    /// The file, when the front end knows it (Python call sites).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub line: usize,
    pub column: usize,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    /// Position in `findings`.
    pub id: usize,
    /// The problem this finding belongs to (the `id` of its headline).
    pub group: usize,
    /// Whether this finding is its problem's headline.
    pub primary: bool,
    pub kind: FindingKind,
    pub tool: String,
    /// The policy, or the policies a pair finding is about. For a covered
    /// policy: the covered one, then the one covering it.
    pub policies: Vec<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SourceRef>,
    /// Findings this one follows from.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub because: Vec<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub format: &'static str,
    /// Grouped by problem: each headline, then its notes.
    pub findings: Vec<Finding>,
}

impl CheckReport {
    /// Number of problems (headlines).
    pub fn problems(&self) -> usize {
        self.findings.iter().filter(|f| f.primary).count()
    }

    pub fn render_text(&self) -> String {
        let mut out = String::new();
        for f in &self.findings {
            let (indent, label) = if f.primary { ("", "warning") } else { ("  ", "note") };
            out.push_str(&format!("{indent}{label}[{}]: ", f.kind.label()));
            if f.primary {
                out.push_str(&format!("{}: ", f.tool));
            }
            out.push_str(&f.message);
            out.push('\n');
            for s in &f.sources {
                let who = if s.policy.is_empty() { String::new() } else { format!("{}: ", s.policy) };
                let file = s.file.as_ref().map_or(String::new(), |f| format!("{f}:"));
                out.push_str(&format!("{indent}  --> {file}{}:{} {who}{}\n", s.line, s.column, s.text));
            }
        }
        if self.findings.is_empty() {
            out.push_str("No warnings.\n");
        } else {
            let (p, n) = (self.problems(), self.findings.len());
            let plural = |k: usize| if k == 1 { "" } else { "s" };
            out.push_str(&format!("{p} problem{} ({n} finding{})\n", plural(p), plural(n)));
        }
        out
    }
}
