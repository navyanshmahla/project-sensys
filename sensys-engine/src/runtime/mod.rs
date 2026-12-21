//! The runtime: a loaded program that keeps each session's history and
//! decides proposed events against it.
//!
//! A session is one run's event log (the events' `run_id`). Events are
//! admitted in order (`core_ir::eval::admit`): `append` stores a completed
//! or failed call or a message, or refuses it; `decide` answers for an
//! event without storing it. What is decided is a proposed call (may it
//! run), a completed call (may its result enter the context) or a message
//! (may it be delivered); the caller appends the last two afterwards. Decisions are exactly `core_ir::eval::decide` on the
//! session's log; `reference` is that definition, and every other backend
//! must agree with it.
//!
//! Loading validates the deployment's environment once, and re-runs the
//! checker with those values in place of `env` (`warnings`).
//!
//! This type speaks JSON (see `core_ir::io`), like `crate::api`.

pub(crate) mod dbsp;
mod reference;
mod trace;

pub use trace::TraceReport;

use crate::api::{errors, load, message, ApiResult};
use crate::check::{check_deployed, CheckReport};
use crate::core_ir::eval::admit::{malformed, Malformed};
use crate::core_ir::io::{decode_environment, decode_event, encode_evaluation, EventError};
use crate::core_ir::{CoreEvaluation, CoreEvent, CoreProgram, Registry};
use crate::core_ir::value::Value;
use serde_json::{json, Value as Json};

/// What every backend decides with.
pub(crate) struct Context {
    pub program: CoreProgram,
    pub registry: Registry,
    pub environment: Value,
}

/// Session state and decisions. `reference::ReferenceBackend` defines the
/// behaviour.
pub(crate) trait Backend {
    /// Store an event at the end of the session's log, or refuse it and
    /// change nothing.
    fn append(&mut self, cx: &Context, session: &str, event: CoreEvent) -> Result<(), Vec<Malformed>>;
    /// Decide a proposal against the session's log. Stores nothing.
    fn decide(&mut self, cx: &Context, session: &str, event: &CoreEvent) -> CoreEvaluation;
    /// Forget a session.
    fn close(&mut self, session: &str);
    /// Save the state to the backend's store, if it has one.
    fn checkpoint(&mut self) -> Result<(), String> {
        Err("this runtime has no store to checkpoint to".into())
    }
}

pub struct Runtime {
    cx: Context,
    backend: Box<dyn Backend>,
    warnings: CheckReport,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Runtime({:?})", self.cx.program.id)
    }
}

impl Runtime {
    /// Loads a program (an artifact or a bare program, as JSON) for a
    /// deployment whose environment is `environment` (JSON, typed by the
    /// program's environment schema; absent fields take their defaults).
    pub fn open(program: &str, environment: &str) -> Result<Self, String> {
        Self::open_backend(program, environment, "reference")
    }

    /// `open` with a named backend: `reference` (the whole log, rescanned
    /// on every decision) or `dbsp` (incremental; needs the `dbsp` cargo
    /// feature). Both decide the same.
    pub fn open_backend(program: &str, environment: &str, backend: &str) -> Result<Self, String> {
        Self::load(program, environment, backend, None)
    }

    /// `open` with the `dbsp` backend and its state kept in the directory
    /// `store`. `checkpoint` saves there; opening the same directory again
    /// continues from the last checkpoint. Everything after it is gone: the
    /// caller appends those events again. A directory written for another
    /// program is refused.
    pub fn open_stored(program: &str, environment: &str, store: &std::path::Path) -> Result<Self, String> {
        Self::load(program, environment, "dbsp", Some(store))
    }

    /// Saves every session's state to the store given to `open_stored`.
    pub fn checkpoint(&mut self) -> Result<(), String> {
        self.backend.checkpoint().map_err(message)
    }

    fn load(
        program: &str,
        environment: &str,
        backend: &str,
        store: Option<&std::path::Path>,
    ) -> Result<Self, String> {
        let program = load(program)?;
        let environment: Json = serde_json::from_str(environment)
            .map_err(|e| message(format!("environment: invalid JSON: {e}")))?;
        let environment = decode_environment(&program, Some(&environment)).map_err(message)?;
        let registry = Registry::builtin();
        let warnings = check_deployed(&program, &registry, &environment);
        let backend: Box<dyn Backend> = match backend {
            "reference" => Box::new(reference::ReferenceBackend::default()),
            #[cfg(feature = "dbsp")]
            "dbsp" => Box::new(
                match store {
                    Some(dir) => dbsp::backend::DbspBackend::open(&program, &registry, dir),
                    None => dbsp::backend::DbspBackend::new(&program, &registry),
                }
                .map_err(message)?,
            ),
            #[cfg(not(feature = "dbsp"))]
            "dbsp" => return Err(message("this build has no dbsp backend (cargo feature `dbsp`)")),
            other => return Err(message(format!("unknown backend `{other}`"))),
        };
        let _ = store;
        Ok(Self { cx: Context { program, registry, environment }, backend, warnings })
    }

    /// The checker's report for this deployment: `env` paths are the loaded
    /// values, so it also finds what only these values make impossible.
    pub fn warnings(&self) -> &CheckReport {
        &self.warnings
    }

    /// Decides an event: `{outputs, rules, malformed, explanation}`.
    /// An event that cannot follow the session's log is decided as malformed.
    /// Only a broken envelope is an error.
    pub fn decide(&mut self, session: &str, event: &str) -> ApiResult {
        let event = parse(event)?;
        Ok(self.decide_json(session, &event)?.to_string())
    }

    /// Appends a completed or failed call, or a message, to the session's log. A refused
    /// event is an error listing the reasons, and changes nothing.
    pub fn append(&mut self, session: &str, event: &str) -> Result<(), String> {
        let event = parse(event)?;
        self.append_json(session, &event).map_err(|refused| match refused {
            EventError::Envelope(text) => message(text),
            EventError::Malformed(reasons) => errors(reasons.iter().map(reason_json).collect()),
        })
    }

    pub fn close_session(&mut self, session: &str) {
        self.backend.close(session);
    }

    pub(crate) fn decide_json(&mut self, session: &str, event: &Json) -> Result<Json, String> {
        let cx = &self.cx;
        Ok(match decode_event(&cx.program, event, true) {
            Err(EventError::Envelope(text)) => return Err(message(text)),
            Err(EventError::Malformed(reasons)) => {
                encode_evaluation(&cx.program, &cx.registry, None, &malformed(&cx.program, &cx.registry, reasons))
            }
            Ok(event) => {
                let evaluation = self.backend.decide(cx, session, &event);
                encode_evaluation(&cx.program, &cx.registry, Some(&event), &evaluation)
            }
        })
    }

    pub(crate) fn append_json(&mut self, session: &str, event: &Json) -> Result<(), EventError> {
        let event = decode_event(&self.cx.program, event, false)?;
        if event.kind == crate::core_ir::tools::ToolStatus::Proposed.kind() {
            return Err(EventError::Envelope(
                "a proposed event is decided, not appended".into(),
            ));
        }
        self.backend.append(&self.cx, session, event).map_err(EventError::Malformed)
    }
}

fn parse(text: &str) -> Result<Json, String> {
    serde_json::from_str(text).map_err(|e| message(format!("invalid JSON: {e}")))
}

/// A malformed reason as JSON: its fields plus a `message`.
pub(crate) fn reason_json(reason: &Malformed) -> Json {
    let mut json = serde_json::to_value(reason).expect("reasons serialize");
    json["message"] = json!(reason.to_string());
    json
}

#[cfg(test)]
pub(crate) mod tests;
