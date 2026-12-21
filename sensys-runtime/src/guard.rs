//! `Guard`: a loaded program, its sessions, and the three decision points.

use crate::canon::{sha256, text};
use crate::journal::Journal;
use crate::judge::{fact, valid, Answers, Judge, Question};
use crate::verdict::{Unanswered, Verdict};
use sensys_engine::Runtime;
use serde_json::{json, Map, Value as Json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

const PROPOSED: &str = "tool_proposed";
const COMPLETED: &str = "tool_completed";
const FAILED: &str = "tool_failed";
const MESSAGE: &str = "message";

/// How many answers the cache holds before it is emptied.
const CACHE_LIMIT: usize = 50_000;

/// A call the runtime was used wrongly, or the engine or a file failed.
/// A refused event is not an error: it is a `Verdict`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The messages of an engine API error (`[{message}]`), as one text.
pub(crate) fn engine_error(error: String) -> Error {
    let messages = match serde_json::from_str::<Json>(&error) {
        Ok(Json::Array(items)) => {
            let found: Vec<&str> = items.iter().filter_map(|e| e["message"].as_str()).collect();
            (!found.is_empty()).then(|| found.join("; "))
        }
        _ => None,
    };
    Error(messages.unwrap_or(error))
}

pub struct Config {
    /// The engine backend: `reference` or `dbsp`.
    pub backend: String,
    /// A directory to keep state in (`Guard::checkpoint`). Needs `dbsp`.
    pub store: Option<PathBuf>,
    /// A file every event and verdict is appended to (`journal`).
    pub journal: Option<PathBuf>,
    /// The decision model. Without one, no question is answered.
    pub judge: Option<Box<dyn Judge>>,
    /// The time now, in nanoseconds. The system clock when absent.
    pub clock: Option<Box<dyn FnMut() -> u64>>,
}

impl Default for Config {
    fn default() -> Self {
        Self { backend: "reference".into(), store: None, journal: None, judge: None, clock: None }
    }
}

/// What happened.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// The model proposed a tool call. `id` names it until its result.
    Call { id: String, tool: String, args: Json },
    /// The call `id` returned.
    Result { id: String, result: Json },
    /// The call `id` failed.
    Failed { id: String, error: Json },
    /// A message was written. `from` is who wrote it (`user`, `agent`,
    /// `system`, or any name). Without an `id` it is `m<step>`.
    Message { id: Option<String>, from: String, to: Option<String>, text: String },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Options {
    /// The agent this event belongs to, for programs that tell agents
    /// apart. A result takes its call's.
    pub agent_id: Option<String>,
    /// The ids in the model's context for this decision, when the caller
    /// knows better than the runtime's own list.
    pub context: Option<Vec<String>>,
    /// When it happened, in nanoseconds. The clock's time when absent.
    pub timestamp: Option<u64>,
}

/// An event that is ready but for the decision model's answers.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    session: String,
    input: Input,
    options: Options,
    kind: &'static str,
    tool: Option<String>,
    /// Every question this event needs, by name.
    needed: Vec<Question>,
    /// The content the questions are about.
    pub state: String,
    /// The questions still to ask: those with no cached answer.
    pub questions: Vec<Question>,
}

struct Call {
    tool: String,
    args: Json,
    agent_id: Option<String>,
}

#[derive(Default)]
struct Session {
    step: u64,
    time: u64,
    /// Proposed calls whose result has not come back, by id.
    calls: BTreeMap<String, Call>,
    /// The ids of what the model can see, oldest first.
    context: Vec<String>,
}

/// A question and the events it must be answered on.
struct Demand {
    question: Question,
    on: Vec<(String, Option<String>)>,
}

pub struct Guard {
    engine: Runtime,
    hash: String,
    messages: bool,
    /// Per event kind, the optional facts the program declares.
    fields: BTreeMap<String, Vec<String>>,
    /// The kinds some policy is written for.
    decides: BTreeSet<String>,
    demands: Vec<Demand>,
    sessions: BTreeMap<String, Session>,
    judge: Option<Box<dyn Judge>>,
    clock: Box<dyn FnMut() -> u64>,
    /// Probabilities already given, by question and content.
    cache: HashMap<String, f64>,
    journal: Option<Journal>,
    store: Option<PathBuf>,
}

fn system_clock() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map(|d| d.as_nanos() as u64).unwrap_or(0)
}

impl Guard {
    /// Loads a program (a JSON artifact) for a deployment whose environment
    /// is `environment` (JSON).
    pub fn open(program: &str, environment: &str, config: Config) -> Result<Self, Error> {
        let engine = match &config.store {
            Some(store) => {
                std::fs::create_dir_all(store).map_err(|e| Error(format!("store `{}`: {e}", store.display())))?;
                Runtime::open_stored(program, environment, &store.join("engine"))
            }
            None => Runtime::open_backend(program, environment, &config.backend),
        }
        .map_err(engine_error)?;
        let parse = |text: String| serde_json::from_str::<Json>(&text).map_err(|e| Error(e.to_string()));
        let shape = parse(sensys_engine::api::shape(program).map_err(engine_error)?)?;
        let names = |value: &Json| -> Vec<String> {
            value.as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
        };
        let fields = shape["fields"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(kind, declared)| (kind.clone(), names(declared)))
            .collect();
        let demands = parse(sensys_engine::api::judgments(program).map_err(engine_error)?)?
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| Demand {
                question: Question {
                    name: d["name"].as_str().unwrap_or_default().into(),
                    question: d["question"].as_str().unwrap_or_default().into(),
                    system: d["system"].as_str().map(String::from),
                },
                on: d["on"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|on| (on["kind"].as_str().unwrap_or_default().into(), on["tool"].as_str().map(String::from)))
                    .collect(),
            })
            .collect();
        let hash = shape["hash"].as_str().unwrap_or_default().to_string();
        let mut guard = Self {
            engine,
            messages: shape["messages"] == true,
            fields,
            decides: names(&shape["decides"]).into_iter().collect(),
            demands,
            sessions: BTreeMap::new(),
            judge: config.judge,
            clock: config.clock.unwrap_or_else(|| Box::new(system_clock)),
            cache: HashMap::new(),
            journal: match &config.journal {
                Some(path) => Some(Journal::open(path).map_err(Error)?),
                None => None,
            },
            store: config.store,
            hash,
        };
        guard.restore()?;
        Ok(guard)
    }

    /// The checker's warnings for this deployment, as text; empty when
    /// there are none.
    pub fn warnings(&self) -> String {
        let report = self.engine.warnings();
        if report.problems() == 0 {
            String::new()
        } else {
            report.render_text()
        }
    }

    /// The model proposed a tool call: may it run.
    pub fn call(&mut self, session: &str, id: &str, tool: &str, args: Json, options: Options) -> Result<Verdict, Error> {
        self.submit(session, Input::Call { id: id.into(), tool: tool.into(), args }, options)
    }

    /// The call `id` returned: may the model see the result. A result that
    /// is refused is kept in the history as withheld.
    pub fn result(&mut self, session: &str, id: &str, result: Json, options: Options) -> Result<Verdict, Error> {
        self.submit(session, Input::Result { id: id.into(), result }, options)
    }

    /// The call `id` failed.
    pub fn failed(&mut self, session: &str, id: &str, error: Json, options: Options) -> Result<Verdict, Error> {
        self.submit(session, Input::Failed { id: id.into(), error }, options)
    }

    /// A message was written: may it be delivered. A refused message is
    /// not kept.
    pub fn message(&mut self, session: &str, from: &str, text: &str, options: Options) -> Result<Verdict, Error> {
        let input = Input::Message { id: None, from: from.into(), to: None, text: text.into() };
        self.submit(session, input, options)
    }

    /// `prepare`, the decision model, `commit`.
    pub fn submit(&mut self, session: &str, input: Input, options: Options) -> Result<Verdict, Error> {
        let pending = self.prepare(session, input, options)?;
        let answers = match (&mut self.judge, pending.questions.is_empty()) {
            (_, true) => Answers::new(),
            (Some(judge), false) => judge.ask(&pending.state, &pending.questions),
            (None, false) => {
                let none = || Err("no decision model is configured".to_string());
                pending.questions.iter().map(|q| (q.name.clone(), none())).collect()
            }
        };
        self.commit(pending, answers)
    }

    /// Checks an input and says what the decision model must be asked
    /// about it. Changes nothing: several may be prepared at once, and one
    /// that is never committed leaves no trace.
    pub fn prepare(&self, session: &str, input: Input, options: Options) -> Result<Pending, Error> {
        let (kind, tool, content) = match &input {
            Input::Call { id, tool, args } => {
                if self.sessions.get(session).is_some_and(|s| s.calls.contains_key(id)) {
                    return Err(Error(format!("call `{id}` was already proposed and has no result yet")));
                }
                (PROPOSED, Some(tool.clone()), args.clone())
            }
            Input::Result { id, result } => (COMPLETED, Some(self.pending_call(session, id)?.tool.clone()), result.clone()),
            Input::Failed { id, error } => (FAILED, Some(self.pending_call(session, id)?.tool.clone()), error.clone()),
            Input::Message { text, .. } => {
                if !self.messages {
                    return Err(Error("this program has no messages (Program.messages())".into()));
                }
                (MESSAGE, None, Json::String(text.clone()))
            }
        };
        let state = text(&content);
        let asked = |on: &(String, Option<String>)| on.0 == kind && (on.1.is_none() || on.1 == tool);
        let needed: Vec<Question> =
            self.demands.iter().filter(|d| d.on.iter().any(asked)).map(|d| d.question.clone()).collect();
        let questions =
            needed.iter().filter(|q| !self.cache.contains_key(&cache_key(q, &state))).cloned().collect();
        Ok(Pending { session: session.into(), input, options, kind, tool, needed, state, questions })
    }

    fn pending_call(&self, session: &str, id: &str) -> Result<&Call, Error> {
        self.sessions
            .get(session)
            .and_then(|s| s.calls.get(id))
            .ok_or_else(|| Error(format!("no proposed call `{id}` is waiting for a result in session `{session}`")))
    }

    /// Decides a prepared event with the decision model's answers, applies
    /// the decision to the session and records it.
    pub fn commit(&mut self, pending: Pending, answers: Answers) -> Result<Verdict, Error> {
        let Pending { session: name, input, options, kind, tool, needed, state, .. } = pending;
        // A result's call must still be waiting: things may have moved on
        // since `prepare`.
        let call_agent = match &input {
            Input::Result { id, .. } | Input::Failed { id, .. } => self.pending_call(&name, id)?.agent_id.clone(),
            _ => None,
        };
        let now = options.timestamp.unwrap_or_else(|| (self.clock)());
        let declared = |guard: &Self, field: &str| {
            guard.fields.get(kind).is_some_and(|fields| fields.iter().any(|f| f == field))
        };

        // The model's answers, as facts on the event.
        let mut judgments = Map::new();
        let mut unanswered = Vec::new();
        for question in &needed {
            let key = cache_key(question, &state);
            let answer = match self.cache.get(&key) {
                Some(p) => Ok(*p),
                None => match answers.get(&question.name) {
                    Some(Ok(p)) if valid(*p) => Ok(*p),
                    Some(Ok(p)) => Err(format!("{p} is not a probability")),
                    Some(Err(error)) => Err(error.clone()),
                    None => Err("the decision model gave no answer".into()),
                },
            };
            match answer {
                Ok(p) => {
                    if self.cache.len() >= CACHE_LIMIT {
                        self.cache.clear();
                    }
                    self.cache.insert(key, p);
                    judgments.insert(question.name.clone(), fact(p));
                }
                Err(error) => unanswered.push(Unanswered { name: question.name.clone(), error }),
            }
        }

        let session = self.sessions.entry(name.clone()).or_default();
        session.step += 1;
        session.time = session.time.max(now);
        let (step, time) = (session.step, session.time);

        let mut event = Map::new();
        let id = match &input {
            Input::Call { id, args, .. } => {
                event.insert("args".into(), args.clone());
                id.clone()
            }
            Input::Result { id, result } | Input::Failed { id, error: result } => {
                let call = &session.calls[id];
                let failed = matches!(input, Input::Failed { .. });
                event.insert("status".into(), json!(if failed { "failed" } else { "completed" }));
                event.insert("args".into(), call.args.clone());
                event.insert(if failed { "error" } else { "result" }.into(), result.clone());
                id.clone()
            }
            Input::Message { id, from, to, text } => {
                event.insert("kind".into(), json!(MESSAGE));
                event.insert("from".into(), json!(from));
                event.insert("text".into(), json!(text));
                if let Some(to) = to {
                    event.insert("to".into(), json!(to));
                }
                id.clone().unwrap_or_else(|| format!("m{step}"))
            }
        };
        match &tool {
            Some(tool) => {
                event.insert("tool".into(), json!(tool));
                event.insert("tool_call_id".into(), json!(id));
            }
            None => {
                event.insert("id".into(), json!(id));
            }
        }
        event.insert("step".into(), json!(step));
        event.insert("timestamp".into(), json!(time));
        if !name.is_empty() {
            event.insert("run_id".into(), json!(name));
        }
        let agent_id = options.agent_id.clone().or(call_agent);
        if let Some(agent) = &agent_id {
            event.insert("agent_id".into(), json!(agent));
        }
        let context = options.context.clone().unwrap_or_else(|| session.context.clone());
        if declared(self, "context") {
            event.insert("context".into(), json!(context));
        }
        if declared(self, "judgments") && !judgments.is_empty() {
            event.insert("judgments".into(), Json::Object(judgments));
        }
        let mut event = Json::Object(event);

        // A proposed call is always decided. Anything else is decided when
        // some policy is written for its kind, and otherwise only recorded.
        let decided = kind == PROPOSED || self.decides.contains(kind);
        let raw = match decided {
            true => {
                let text = self.engine.decide(&name, &event.to_string()).map_err(engine_error)?;
                serde_json::from_str::<Json>(&text).map_err(|e| Error(e.to_string()))?
            }
            false => Json::Null,
        };
        let subject = match kind {
            PROPOSED => "tool call",
            MESSAGE => "message",
            _ => "tool result",
        };
        let (decision, mut reason, reasons, malformed) = match &raw {
            Json::Null => {
                ("allow".to_string(), format!("ALLOW: no policy is written for a {subject}."), json!([]), json!([]))
            }
            raw => {
                let decision = raw["outputs"]["decision"]
                    .as_str()
                    .ok_or_else(|| Error("the program has no `decision` output".into()))?;
                let explained = &raw["explanation"]["outputs"]["decision"];
                (
                    decision.to_string(),
                    explained["message"].as_str().unwrap_or_default().to_string(),
                    explained["reasons"].clone(),
                    raw["malformed"].clone(),
                )
            }
        };
        let is_malformed = malformed.as_array().is_some_and(|reasons| !reasons.is_empty());
        let allowed = matches!(decision.as_str(), "allow" | "warn");
        if !allowed {
            for missing in &unanswered {
                reason.push_str(&format!(" The decision model did not answer `{}`: {}.", missing.name, missing.error));
            }
        }

        // Apply it.
        let session = self.sessions.get_mut(&name).expect("the session was just used");
        let (mut stored, mut withheld) = (false, false);
        match &input {
            Input::Call { id, tool, args } => {
                if !is_malformed {
                    let call = Call { tool: tool.clone(), args: args.clone(), agent_id };
                    session.calls.insert(id.clone(), call);
                }
            }
            // A malformed event cannot enter the history; its call keeps
            // waiting for a result that can.
            _ if is_malformed => {}
            Input::Result { id, .. } | Input::Failed { id, .. } => {
                // The call happened either way, so it is kept. A refused
                // result is kept as one the model never saw.
                withheld = !allowed;
                if withheld && kind == COMPLETED && declared(self, "withheld") {
                    event["withheld"] = json!(true);
                }
                self.engine.append(&name, &event.to_string()).map_err(engine_error)?;
                stored = true;
                let session = self.sessions.get_mut(&name).expect("the session was just used");
                session.calls.remove(id);
                if !withheld {
                    session.context.push(id.clone());
                }
            }
            Input::Message { .. } => {
                if allowed {
                    self.engine.append(&name, &event.to_string()).map_err(engine_error)?;
                    stored = true;
                    self.sessions.get_mut(&name).expect("the session was just used").context.push(id.clone());
                }
            }
        }

        let verdict = Verdict {
            held: decision == "require_human_approval",
            decision,
            allowed,
            reason,
            reasons,
            unanswered,
            malformed,
            stored,
            withheld,
            decided,
            event,
            raw,
        };
        if let Some(journal) = &mut self.journal {
            journal.record(&name, &self.hash, &verdict).map_err(Error)?;
        }
        Ok(verdict)
    }

    /// The ids the runtime takes to be in the model's context, oldest
    /// first.
    pub fn context(&self, session: &str) -> Vec<String> {
        self.sessions.get(session).map(|s| s.context.clone()).unwrap_or_default()
    }

    /// These items are no longer in the model's context (compaction, a
    /// trimmed window). They stay in the session's history.
    pub fn forget(&mut self, session: &str, ids: &[String]) {
        if let Some(session) = self.sessions.get_mut(session) {
            session.context.retain(|id| !ids.contains(id));
        }
    }

    /// Forgets a session: its history, its waiting calls and its context.
    pub fn close(&mut self, session: &str) {
        self.engine.close_session(session);
        self.sessions.remove(session);
    }

    /// Saves every session to the store. Opening the same store again
    /// continues from here; what came after is gone.
    pub fn checkpoint(&mut self) -> Result<(), Error> {
        let store = self.store.clone().ok_or_else(|| Error("this guard has no store to checkpoint to".into()))?;
        self.engine.checkpoint().map_err(engine_error)?;
        let sessions: Map<String, Json> = self
            .sessions
            .iter()
            .map(|(name, s)| {
                let calls: Map<String, Json> = s
                    .calls
                    .iter()
                    .map(|(id, c)| (id.clone(), json!({"tool": c.tool, "args": c.args, "agent_id": c.agent_id})))
                    .collect();
                (name.clone(), json!({"step": s.step, "time": s.time, "calls": calls, "context": s.context}))
            })
            .collect();
        let state = json!({"program": self.hash, "sessions": sessions});
        // Written whole or not at all.
        let (path, draft) = (store.join("guard.json"), store.join("guard.json.new"));
        std::fs::write(&draft, state.to_string())
            .and_then(|_| std::fs::rename(&draft, &path))
            .map_err(|e| Error(format!("store `{}`: {e}", store.display())))
    }

    /// Loads what `checkpoint` saved, when the store has it.
    fn restore(&mut self) -> Result<(), Error> {
        let Some(path) = self.store.as_ref().map(|store| store.join("guard.json")) else {
            return Ok(());
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Ok(());
        };
        let bad = |what: &str| Error(format!("store `{}`: {what}", path.display()));
        let state: Json = serde_json::from_str(&text).map_err(|e| bad(&e.to_string()))?;
        if state["program"] != json!(self.hash) {
            return Err(bad("it was written for another program"));
        }
        for (name, saved) in state["sessions"].as_object().into_iter().flatten() {
            let mut session = Session {
                step: saved["step"].as_u64().ok_or_else(|| bad("a session has no step"))?,
                time: saved["time"].as_u64().ok_or_else(|| bad("a session has no time"))?,
                ..Session::default()
            };
            for (id, call) in saved["calls"].as_object().into_iter().flatten() {
                let call = Call {
                    tool: call["tool"].as_str().ok_or_else(|| bad("a call has no tool"))?.into(),
                    args: call["args"].clone(),
                    agent_id: call["agent_id"].as_str().map(String::from),
                };
                session.calls.insert(id.clone(), call);
            }
            session.context =
                saved["context"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
            self.sessions.insert(name.clone(), session);
        }
        Ok(())
    }
}

/// One answer's place in the cache: the question as asked, and the content.
fn cache_key(question: &Question, state: &str) -> String {
    let system = question.system.as_deref().unwrap_or_default();
    sha256(&format!("{}\u{0}{}\u{0}{}\u{0}{}", question.name, question.question, system, state))
}
