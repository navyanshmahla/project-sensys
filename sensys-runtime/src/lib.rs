//! The SenSys runtime core.
//!
//! The engine (`sensys-engine`) decides one event against a session's
//! history, and expects whoever calls it to build that event: number the
//! steps, remember a call's arguments until its result comes back, say
//! what is in the model's context (everything it was shown this session), ask the decision model its questions
//! and write the answers on the event, and mark a result the model must
//! not see as withheld.
//!
//! `Guard` does that work. A host (a proxy, a gateway, an SDK wrapper)
//! tells it three things, and acts on the `Verdict` it gets back:
//!
//! - the model proposed a tool call (`Guard::call`): may it run;
//! - a call returned (`Guard::result`, `Guard::failed`): may the model see
//!   the result;
//! - a message was written (`Guard::message`): may it be delivered.
//!
//! This crate has no server and speaks no provider's wire format. The
//! engine still runs no model: the decision model is called here, through
//! `Judge` (`http::Decisions` is the client for a decisions API), and its
//! answers reach a policy as facts stored on the event.
//!
//! Each of those calls is `Guard::prepare` (which questions does this
//! event need) and `Guard::commit` (here are the answers), so a host that
//! does its own I/O can ask the model without holding the guard.

mod canon;
mod guard;
#[cfg(feature = "http")]
pub mod http;
pub mod journal;
mod judge;
mod verdict;

pub use guard::{Config, Error, Guard, Input, Options, Pending};
pub use judge::{Answers, Judge, Question};
pub use verdict::{Unanswered, Verdict};

#[cfg(test)]
mod tests;
