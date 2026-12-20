//! The reference backend: each session's whole log, and the reference
//! evaluator over it on every decision. Slow by design; it is the
//! specification other backends are tested against.

use super::{Backend, Context};
use crate::core_ir::eval::admit::{malformed, Malformed, Tip};
use crate::core_ir::{evaluate, CoreEvaluation, CoreEvent, CoreInput};
use std::collections::BTreeMap;

#[derive(Default)]
struct Log {
    events: Vec<CoreEvent>,
    tip: Tip,
}

#[derive(Default)]
pub(crate) struct ReferenceBackend {
    sessions: BTreeMap<String, Log>,
}

impl Backend for ReferenceBackend {
    fn append(&mut self, cx: &Context, session: &str, event: CoreEvent) -> Result<(), Vec<Malformed>> {
        let log = self.sessions.entry(session.into()).or_default();
        log.tip.admit(&cx.program, &event)?;
        log.events.push(event);
        Ok(())
    }

    fn decide(&mut self, cx: &Context, session: &str, event: &CoreEvent) -> CoreEvaluation {
        let log = self.sessions.entry(session.into()).or_default();
        let reasons = log.tip.check(&cx.program, event);
        if !reasons.is_empty() {
            return malformed(&cx.program, &cx.registry, reasons);
        }
        // Lend the log to the evaluator instead of copying it.
        let input = CoreInput {
            event: event.clone(),
            history: std::mem::take(&mut log.events),
            environment: cx.environment.clone(),
        };
        let evaluation = evaluate(&cx.program, &cx.registry, &input);
        log.events = input.history;
        evaluation
    }

    fn close(&mut self, session: &str) {
        self.sessions.remove(session);
    }
}
