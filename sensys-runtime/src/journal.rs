//! The journal: every event the runtime saw and what it decided, in order,
//! in a file that shows when it has been changed.
//!
//! One JSON object per line:
//!
//! ```text
//! {"seq", "session", "program", "event", "decided", "decision", "stored",
//!  "withheld", "unanswered", "prev", "hash"}
//! ```
//!
//! `event` is the event exactly as the engine got it, with the decision
//! model's answers on it. `hash` is the SHA-256 of the line without `hash`
//! (canonical JSON), and `prev` is the hash of the line before, so a
//! changed, removed or reordered line breaks the chain (`verify`).
//!
//! The answers are stored facts, so `replay` decides every event again
//! with the engine alone, with no decision model, and must get the same
//! decisions.

use crate::canon::{canon, sha256};
use crate::verdict::Verdict;
use sensys_engine::Runtime;
use serde_json::{json, Value as Json};
use std::io::{BufRead, Write};
use std::path::Path;

/// The `prev` of the first line.
const START: &str = "sha256:start";

pub(crate) struct Journal {
    file: std::fs::File,
    seq: u64,
    prev: String,
}

impl Journal {
    /// Opens a journal to append to. An existing one must be whole.
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        let (seq, prev) = if path.exists() { read(path)?.1 } else { (0, START.to_string()) };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| format!("journal `{}`: {e}", path.display()))?;
        Ok(Self { file, seq, prev })
    }

    pub(crate) fn record(&mut self, session: &str, program: &str, verdict: &Verdict) -> Result<(), String> {
        let unanswered: Vec<Json> =
            verdict.unanswered.iter().map(|u| json!({"name": u.name, "error": u.error})).collect();
        let mut entry = json!({
            "seq": self.seq + 1,
            "session": session,
            "program": program,
            "event": verdict.event,
            "decided": verdict.decided,
            "decision": verdict.decision,
            "stored": verdict.stored,
            "withheld": verdict.withheld,
            "unanswered": unanswered,
            "prev": self.prev,
        });
        let hash = sha256(&canon(&entry));
        entry["hash"] = json!(hash);
        writeln!(self.file, "{}", canon(&entry)).and_then(|_| self.file.flush()).map_err(|e| format!("journal: {e}"))?;
        self.seq += 1;
        self.prev = hash;
        Ok(())
    }
}

/// Reads a journal and checks its chain: the entries, and the last
/// sequence number and hash.
fn read(path: &Path) -> Result<(Vec<Json>, (u64, String)), String> {
    let at = |line: usize, what: &str| format!("journal `{}` line {line}: {what}", path.display());
    let file = std::fs::File::open(path).map_err(|e| format!("journal `{}`: {e}", path.display()))?;
    let (mut entries, mut seq, mut prev) = (Vec::new(), 0u64, START.to_string());
    for (index, line) in std::io::BufReader::new(file).lines().enumerate() {
        let number = index + 1;
        let line = line.map_err(|e| at(number, &e.to_string()))?;
        let mut entry: Json = serde_json::from_str(&line).map_err(|e| at(number, &format!("not JSON: {e}")))?;
        let hash = entry.as_object_mut().and_then(|e| e.remove("hash"));
        if entry["seq"] != json!(seq + 1) {
            return Err(at(number, &format!("expected entry {}, a line is missing or out of order", seq + 1)));
        }
        if entry["prev"] != json!(prev) {
            return Err(at(number, "it does not follow the line before it"));
        }
        let expected = sha256(&canon(&entry));
        if hash != Some(json!(expected)) {
            return Err(at(number, "it was changed after it was written"));
        }
        seq += 1;
        prev = expected;
        entries.push(entry);
    }
    Ok((entries, (seq, prev)))
}

/// Checks that a journal is whole: nothing changed, removed, added in the
/// middle or reordered. Returns how many entries it has. (Lines cut off
/// the end cannot be seen from the file alone: keep the last hash
/// elsewhere to catch that.)
pub fn verify(path: &Path) -> Result<usize, String> {
    Ok(read(path)?.0.len())
}

/// The last entry's hash: what to keep elsewhere to prove the journal has
/// not been cut short.
pub fn head(path: &Path) -> Result<String, String> {
    Ok(read(path)?.1 .1)
}

/// A decision that did not come out the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mismatch {
    pub seq: u64,
    pub recorded: String,
    pub replayed: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Replay {
    pub entries: usize,
    pub decided: usize,
    pub mismatches: Vec<Mismatch>,
}

/// Decides every journaled event again with the engine alone and compares.
/// The decision model is not called: its answers are on the events.
pub fn replay(program: &str, environment: &str, backend: &str, path: &Path) -> Result<Replay, String> {
    let entries = read(path)?.0;
    let mut engine = Runtime::open_backend(program, environment, backend)?;
    let mut report = Replay { entries: entries.len(), ..Replay::default() };
    for entry in &entries {
        let session = entry["session"].as_str().unwrap_or_default();
        let event = entry["event"].to_string();
        if entry["decided"] == true {
            // Decided as it was: before it was marked withheld.
            let mut asked = entry["event"].clone();
            if let Some(fields) = asked.as_object_mut() {
                fields.remove("withheld");
            }
            let raw: Json = serde_json::from_str(&engine.decide(session, &asked.to_string())?)
                .map_err(|e| e.to_string())?;
            let replayed = raw["outputs"]["decision"].as_str().unwrap_or_default().to_string();
            let recorded = entry["decision"].as_str().unwrap_or_default().to_string();
            report.decided += 1;
            if replayed != recorded {
                report.mismatches.push(Mismatch { seq: entry["seq"].as_u64().unwrap_or(0), recorded, replayed });
            }
        }
        if entry["stored"] == true {
            engine.append(session, &event)?;
        }
    }
    Ok(report)
}
