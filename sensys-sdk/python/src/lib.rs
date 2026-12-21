//! `sensys._native`: the engine's JSON API (`sensys_engine::api`) and
//! runtime (`sensys_engine::Runtime`), and the runtime core
//! (`sensys_runtime::Guard`), for the `sensys` Python package.
//! Everything takes and returns JSON text; an engine error raises
//! `SensysError` whose argument is the JSON error list.

use pyo3::create_exception;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use sensys_engine::{api, LoweringContext, TraceReport};

create_exception!(_native, SensysError, PyException);

fn raise(result: Result<String, String>) -> PyResult<String> {
    result.map_err(SensysError::new_err)
}

/// Compile `.sensys` source to a core IR artifact.
#[pyfunction]
#[pyo3(signature = (source, path, id, version, environment_id))]
fn compile_source(source: &str, path: &str, id: String, version: String, environment_id: String) -> PyResult<String> {
    raise(api::compile_source(
        source,
        path,
        LoweringContext {
            policy_bundle_id: id,
            version,
            environment_id,
        },
    ))
}

/// Plan, type and check a draft program.
#[pyfunction]
fn finish_draft(draft: &str) -> PyResult<String> {
    raise(api::finish_draft(draft))
}

/// The tool-call event kinds for a list of tool schemas.
#[pyfunction]
fn tool_event_kinds(tools: &str) -> PyResult<String> {
    raise(api::tool_event_kinds(tools))
}

/// A program's event kinds, from `{tools, messages?, withheld?, context?, judgments?}`.
#[pyfunction]
fn event_kinds(spec: &str) -> PyResult<String> {
    raise(api::event_kinds(spec))
}

/// The questions a program asks of a model, and where each must be answered.
#[pyfunction]
fn judgments(program: &str) -> PyResult<String> {
    raise(api::judgments(program))
}

/// Compile-time warnings for a program.
#[pyfunction]
fn check(program: &str) -> PyResult<String> {
    raise(api::check(program))
}

/// One decision.
#[pyfunction]
fn evaluate(program: &str, input: &str) -> PyResult<String> {
    raise(api::evaluate(program, input))
}

/// The registered extensions.
#[pyfunction]
fn registry() -> String {
    api::registry()
}

/// The program without source origins.
#[pyfunction]
fn strip_origins(program: &str) -> PyResult<String> {
    raise(api::strip_origins(program))
}

/// The artifact as canonical CBOR.
#[pyfunction]
fn to_cbor<'py>(py: Python<'py>, program: &str) -> PyResult<Bound<'py, PyBytes>> {
    let bytes = api::to_cbor(program).map_err(SensysError::new_err)?;
    Ok(PyBytes::new(py, &bytes))
}

/// A loaded program with session state (`sensys_engine::Runtime`).
#[pyclass(unsendable)]
struct Runtime(sensys_engine::Runtime);

#[pymethods]
impl Runtime {
    #[new]
    #[pyo3(signature = (program, environment, backend, store=None))]
    fn new(program: &str, environment: &str, backend: &str, store: Option<&str>) -> PyResult<Self> {
        match store {
            Some(dir) => sensys_engine::Runtime::open_stored(program, environment, std::path::Path::new(dir)),
            None => sensys_engine::Runtime::open_backend(program, environment, backend),
        }
        .map(Self)
        .map_err(SensysError::new_err)
    }

    fn checkpoint(&mut self) -> PyResult<()> {
        self.0.checkpoint().map_err(SensysError::new_err)
    }

    /// The check report for this deployment's environment, plus its `text`.
    fn warnings(&self) -> String {
        let report = self.0.warnings();
        let mut json = serde_json::to_value(report).expect("reports serialize");
        json["text"] = report.render_text().into();
        json.to_string()
    }

    fn decide(&mut self, session: &str, event: &str) -> PyResult<String> {
        raise(self.0.decide(session, event))
    }

    fn append(&mut self, session: &str, event: &str) -> PyResult<()> {
        self.0.append(session, event).map_err(SensysError::new_err)
    }

    fn close_session(&mut self, session: &str) {
        self.0.close_session(session);
    }

    /// Replays trace files (JSON Lines) and returns the report, plus its `text`.
    fn replay(&mut self, paths: Vec<String>, max_examples: usize) -> PyResult<String> {
        let mut report = TraceReport::new(max_examples);
        let plain = |text: String| SensysError::new_err(serde_json::json!([{ "message": text }]).to_string());
        for path in &paths {
            let file = std::fs::File::open(path).map_err(|e| plain(format!("failed to read `{path}`: {e}")))?;
            self.0.replay(path, std::io::BufReader::new(file), &mut report).map_err(plain)?;
        }
        let mut json: serde_json::Value = serde_json::from_str(&report.to_json()).expect("reports are JSON");
        json["text"] = report.render_text().into();
        Ok(json.to_string())
    }
}

fn plain(error: impl ToString) -> PyErr {
    SensysError::new_err(serde_json::json!([{ "message": error.to_string() }]).to_string())
}

/// A decisions API client (`sensys_runtime::http::Decisions`). `ask` lets
/// other Python threads run while it waits for the model.
#[pyclass(frozen)]
struct Decisions(sensys_runtime::http::Decisions);

#[pymethods]
impl Decisions {
    /// `config` is `{base_url, model, path?, api_key?, retries?, timeout?,
    /// max_state_chars?}` as JSON.
    #[new]
    fn new(config: &str) -> PyResult<Self> {
        let config: serde_json::Value = serde_json::from_str(config).map_err(plain)?;
        let text = |key: &str| config[key].as_str();
        let mut client = sensys_runtime::http::Decisions::new(
            text("base_url").ok_or_else(|| plain("the decision model needs a base_url"))?,
            text("model").ok_or_else(|| plain("the decision model needs a model"))?,
        );
        if let Some(path) = text("path") {
            client = client.path(path);
        }
        if let Some(key) = text("api_key") {
            client = client.api_key(key);
        }
        if let Some(retries) = config["retries"].as_u64() {
            client = client.retries(retries as u32);
        }
        if let Some(seconds) = config["timeout"].as_f64() {
            client = client.timeout(std::time::Duration::from_secs_f64(seconds.max(0.0)));
        }
        if let Some(chars) = config["max_state_chars"].as_u64() {
            client = client.max_state_chars(chars as usize);
        }
        Ok(Self(client))
    }

    /// `questions` is `[{name, question, system}]` as JSON. Returns
    /// `{name: {"p": probability} | {"error": text}}` as JSON.
    fn ask(&self, py: Python<'_>, state: &str, questions: &str) -> PyResult<String> {
        let questions = questions_from(questions)?;
        let mut client = self.0.clone();
        let answers = py.detach(|| sensys_runtime::Judge::ask(&mut client, state, &questions));
        let answers: serde_json::Map<String, serde_json::Value> = answers
            .into_iter()
            .map(|(name, answer)| {
                let answer = match answer {
                    Ok(p) => serde_json::json!({ "p": p }),
                    Err(error) => serde_json::json!({ "error": error }),
                };
                (name, answer)
            })
            .collect();
        Ok(serde_json::Value::Object(answers).to_string())
    }
}

fn questions_from(text: &str) -> PyResult<Vec<sensys_runtime::Question>> {
    let json: serde_json::Value = serde_json::from_str(text).map_err(plain)?;
    let list = json.as_array().ok_or_else(|| plain("questions are a list"))?;
    Ok(list
        .iter()
        .map(|q| sensys_runtime::Question {
            name: q["name"].as_str().unwrap_or_default().into(),
            question: q["question"].as_str().unwrap_or_default().into(),
            system: q["system"].as_str().map(String::from),
        })
        .collect())
}

fn questions_json(questions: &[sensys_runtime::Question]) -> String {
    let asked: Vec<serde_json::Value> = questions
        .iter()
        .map(|q| serde_json::json!({"name": q.name, "question": q.question, "system": q.system}))
        .collect();
    serde_json::Value::Array(asked).to_string()
}

/// An event that was checked and is waiting for the decision model's
/// answers (`sensys_runtime::Pending`). It is used up by `Guard.commit`.
#[pyclass]
struct Pending(Option<sensys_runtime::Pending>);

#[pymethods]
impl Pending {
    /// The content the questions are about.
    #[getter]
    fn state(&self) -> String {
        self.0.as_ref().map(|p| p.state.clone()).unwrap_or_default()
    }

    /// The questions to ask, `[{name, question, system}]` as JSON.
    #[getter]
    fn questions(&self) -> String {
        questions_json(self.0.as_ref().map(|p| p.questions.as_slice()).unwrap_or_default())
    }
}

/// The runtime core (`sensys_runtime::Guard`). It holds no decision model:
/// the Python side asks between `prepare` and `commit`.
#[pyclass(unsendable)]
struct Guard(sensys_runtime::Guard);

#[pymethods]
impl Guard {
    #[new]
    #[pyo3(signature = (program, environment, backend, store=None, journal=None))]
    fn new(program: &str, environment: &str, backend: &str, store: Option<&str>, journal: Option<&str>) -> PyResult<Self> {
        let config = sensys_runtime::Config {
            backend: backend.into(),
            store: store.map(Into::into),
            journal: journal.map(Into::into),
            judge: None,
            clock: None,
        };
        sensys_runtime::Guard::open(program, environment, config).map(Self).map_err(plain)
    }

    fn warnings(&self) -> String {
        self.0.warnings()
    }

    /// Checks one input (`{call|result|failed|message: {...}}`, options as
    /// JSON) and says what to ask about it. Changes nothing.
    fn prepare(&self, session: &str, input: &str, options: &str) -> PyResult<Pending> {
        let input: serde_json::Value = serde_json::from_str(input).map_err(plain)?;
        let options: serde_json::Value = serde_json::from_str(options).map_err(plain)?;
        let text = |value: &serde_json::Value, key: &str| -> PyResult<String> {
            value[key].as_str().map(String::from).ok_or_else(|| plain(format!("`{key}` must be a string")))
        };
        let optional = |value: &serde_json::Value, key: &str| value[key].as_str().map(String::from);
        let input = if let Some(call) = input.get("call") {
            sensys_runtime::Input::Call { id: text(call, "id")?, tool: text(call, "tool")?, args: call["args"].clone() }
        } else if let Some(result) = input.get("result") {
            sensys_runtime::Input::Result { id: text(result, "id")?, result: result["result"].clone() }
        } else if let Some(failed) = input.get("failed") {
            sensys_runtime::Input::Failed { id: text(failed, "id")?, error: failed["error"].clone() }
        } else if let Some(message) = input.get("message") {
            sensys_runtime::Input::Message {
                id: optional(message, "id"),
                from: text(message, "from")?,
                to: optional(message, "to"),
                text: text(message, "text")?,
            }
        } else {
            return Err(plain("an input is a call, a result, a failed call or a message"));
        };
        let options =
            sensys_runtime::Options { agent_id: optional(&options, "agent_id"), timestamp: options["timestamp"].as_u64() };
        self.0.prepare(session, input, options).map(|p| Pending(Some(p))).map_err(plain)
    }

    /// Decides a prepared event. `answers` is `{name: {"p": probability} |
    /// {"error": text}}` as JSON; a question left out has no answer.
    fn commit(&mut self, pending: &mut Pending, answers: &str) -> PyResult<String> {
        let pending = pending.0.take().ok_or_else(|| plain("this event was already committed"))?;
        let given: serde_json::Value = serde_json::from_str(answers).map_err(plain)?;
        let answers = pending
            .questions
            .iter()
            .map(|q| {
                let answer = match given.get(&q.name) {
                    Some(a) => match (a["p"].as_f64(), a["error"].as_str()) {
                        (Some(p), _) => Ok(p),
                        (None, Some(error)) => Err(error.to_string()),
                        (None, None) => Err("the decision model gave no answer".to_string()),
                    },
                    None => Err("the decision model gave no answer".to_string()),
                };
                (q.name.clone(), answer)
            })
            .collect();
        let verdict = self.0.commit(pending, answers).map_err(plain)?;
        Ok(verdict.to_json().to_string())
    }

    fn context(&self, session: &str) -> Vec<String> {
        self.0.context(session)
    }

    fn close(&mut self, session: &str) {
        self.0.close(session);
    }

    fn checkpoint(&mut self) -> PyResult<()> {
        self.0.checkpoint().map_err(plain)
    }
}

/// How many entries a journal has, after checking it is whole.
#[pyfunction]
fn journal_verify(path: &str) -> PyResult<usize> {
    sensys_runtime::journal::verify(std::path::Path::new(path)).map_err(plain)
}

/// The hash of a journal's last entry.
#[pyfunction]
fn journal_head(path: &str) -> PyResult<String> {
    sensys_runtime::journal::head(std::path::Path::new(path)).map_err(plain)
}

/// Decides a journal's events again with the engine alone:
/// `{entries, decided, mismatches: [{seq, recorded, replayed}]}`.
#[pyfunction]
fn journal_replay(program: &str, environment: &str, backend: &str, path: &str) -> PyResult<String> {
    let report = sensys_runtime::journal::replay(program, environment, backend, std::path::Path::new(path))
        .map_err(|e| if e.trim_start().starts_with('[') { SensysError::new_err(e) } else { plain(e) })?;
    let mismatches: Vec<serde_json::Value> = report
        .mismatches
        .iter()
        .map(|m| serde_json::json!({"seq": m.seq, "recorded": m.recorded, "replayed": m.replayed}))
        .collect();
    Ok(serde_json::json!({"entries": report.entries, "decided": report.decided, "mismatches": mismatches}).to_string())
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("SensysError", m.py().get_type::<SensysError>())?;
    m.add_function(wrap_pyfunction!(compile_source, m)?)?;
    m.add_function(wrap_pyfunction!(finish_draft, m)?)?;
    m.add_function(wrap_pyfunction!(tool_event_kinds, m)?)?;
    m.add_function(wrap_pyfunction!(event_kinds, m)?)?;
    m.add_function(wrap_pyfunction!(judgments, m)?)?;
    m.add_function(wrap_pyfunction!(check, m)?)?;
    m.add_function(wrap_pyfunction!(evaluate, m)?)?;
    m.add_function(wrap_pyfunction!(registry, m)?)?;
    m.add_function(wrap_pyfunction!(strip_origins, m)?)?;
    m.add_function(wrap_pyfunction!(to_cbor, m)?)?;
    m.add_class::<Runtime>()?;
    m.add_class::<Guard>()?;
    m.add_class::<Decisions>()?;
    m.add_class::<Pending>()?;
    m.add_function(wrap_pyfunction!(journal_verify, m)?)?;
    m.add_function(wrap_pyfunction!(journal_head, m)?)?;
    m.add_function(wrap_pyfunction!(journal_replay, m)?)?;
    Ok(())
}
