//! The decision model, as the runtime sees it.

use std::collections::BTreeMap;

/// One yes/no question about a piece of content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// The mark's name; answers are keyed by it.
    pub name: String,
    pub question: String,
    /// The system prompt the program sets for the model, if any.
    pub system: Option<String>,
}

impl Question {
    /// The question with its system prompt in front, for an API that takes
    /// one text per question.
    pub fn instructions(&self) -> String {
        match &self.system {
            Some(system) => format!("{system}\n\n{}", self.question),
            None => self.question.clone(),
        }
    }
}

/// Per question: the probability that the answer is yes (0 to 1), or why
/// there is none. A question left out has no answer.
pub type Answers = BTreeMap<String, Result<f64, String>>;

/// Something that answers questions about a piece of content: a decision
/// model behind an API, a table in a test, a callable in Python.
pub trait Judge {
    /// `state` is the content. Every question is about the same state.
    fn ask(&mut self, state: &str, questions: &[Question]) -> Answers;
}

impl<F: FnMut(&str, &[Question]) -> Answers> Judge for F {
    fn ask(&mut self, state: &str, questions: &[Question]) -> Answers {
        self(state, questions)
    }
}

/// A probability of yes as the fact a policy reads: the answer, and how
/// sure the model is of that answer. `min_score = 0.9` on a mark then
/// means "yes with a probability of at least 0.9".
pub(crate) fn fact(p: f64) -> serde_json::Value {
    let yes = p >= 0.5;
    serde_json::json!({"answer": yes, "score": if yes { p } else { 1.0 - p }})
}

/// Whether `p` is a probability.
pub(crate) fn valid(p: f64) -> bool {
    p.is_finite() && (0.0..=1.0).contains(&p)
}
