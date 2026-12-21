//! What the runtime tells its caller about one event.

use serde_json::{json, Value as Json};

/// A question the decision model did not answer, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unanswered {
    pub name: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// `allow`, `warn`, `require_human_approval` or `block`.
    pub decision: String,
    /// The caller may go on: run the call, show the result, deliver the
    /// message. True for `allow` and `warn`.
    pub allowed: bool,
    /// Not allowed until a person approves (`require_human_approval`).
    pub held: bool,
    /// Why, in words. Fit to give to the model in place of what was
    /// refused.
    pub reason: String,
    /// The same as data: one entry per deciding policy.
    pub reasons: Json,
    /// Questions the decision model did not answer. A policy that needed
    /// one came out missing.
    pub unanswered: Vec<Unanswered>,
    /// Why the event itself was refused, when it was malformed.
    pub malformed: Json,
    /// Whether the event is now in the session's history.
    pub stored: bool,
    /// A result that is in the history but that the model must not see.
    pub withheld: bool,
    /// Whether any policy ran. False for an event no policy is written
    /// for, which is only recorded.
    pub decided: bool,
    /// The event exactly as the engine got it.
    pub event: Json,
    /// The engine's whole decision; null when nothing was decided.
    pub raw: Json,
}

impl Verdict {
    pub fn to_json(&self) -> Json {
        json!({
            "decision": self.decision,
            "allowed": self.allowed,
            "held": self.held,
            "reason": self.reason,
            "reasons": self.reasons,
            "unanswered": self.unanswered.iter().map(|u| json!({"name": u.name, "error": u.error})).collect::<Vec<_>>(),
            "malformed": self.malformed,
            "stored": self.stored,
            "withheld": self.withheld,
            "decided": self.decided,
            "event": self.event,
            "raw": self.raw,
        })
    }
}
