//! `sensys._native`: the engine's JSON API (`sensys_engine::api`) and
//! runtime (`sensys_engine::Runtime`) for the `sensys` Python package.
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
    Ok(())
}
