//! `sensys._native`: the engine's JSON API (`sensys_engine::api`) for the
//! `sensys` Python package. Every function takes and returns JSON text; an
//! engine error raises `SensysError` whose argument is the JSON error list.

use pyo3::create_exception;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use sensys_engine::{api, LoweringContext};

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

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("SensysError", m.py().get_type::<SensysError>())?;
    m.add_function(wrap_pyfunction!(compile_source, m)?)?;
    m.add_function(wrap_pyfunction!(finish_draft, m)?)?;
    m.add_function(wrap_pyfunction!(tool_event_kinds, m)?)?;
    m.add_function(wrap_pyfunction!(check, m)?)?;
    m.add_function(wrap_pyfunction!(evaluate, m)?)?;
    m.add_function(wrap_pyfunction!(registry, m)?)?;
    m.add_function(wrap_pyfunction!(strip_origins, m)?)?;
    m.add_function(wrap_pyfunction!(to_cbor, m)?)?;
    Ok(())
}
