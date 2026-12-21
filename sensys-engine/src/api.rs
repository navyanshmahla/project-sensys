//! A JSON-in, JSON-out API for bindings in other languages (the Python
//! SDK). Core IR types stay private to the crate; everything here takes and
//! returns JSON text.
//!
//! A program is passed as the artifact `{"format": "sensys.core.v1",
//! "program": …}`, or as a bare program. Programs are returned as artifacts.
//! Every function checks the programs it is given.
//!
//! An error is a JSON array of `{message, line?, column?, file?, rule?,
//! query?, rendered?}`.

use crate::compiled::CORE_FORMAT;
use crate::core_ir::draft::{finish, DraftError, DraftProgram};
use crate::core_ir::eval::admit::malformed;
use crate::core_ir::io::{decode_input, encode_evaluation, Decoded};
use crate::core_ir::ir::{CoreProgram, EventKindDecl, Origin};
use crate::core_ir::judgments::{demands, extra_fields};
use crate::core_ir::messages::{message_kind, MESSAGE};
use crate::core_ir::tools::{tool_event_kinds as tool_kinds, tool_event_kinds_with};
use crate::core_ir::ir::JudgmentDecl;
use crate::core_ir::validate::validate_schema;
use crate::core_ir::{decide, Registry};
use crate::frontend::{compile_sensys_core_diagnostics, LoweringContext};
use crate::logical_plan::ir::ToolSchemaIr;
use serde_json::{json, Value as Json};

/// JSON text, or a JSON array of errors.
pub type ApiResult = Result<String, String>;

pub(crate) fn errors(items: Vec<Json>) -> String {
    Json::Array(items).to_string()
}

pub(crate) fn message(text: impl Into<String>) -> String {
    errors(vec![json!({ "message": text.into() })])
}

fn origin_fields(error: &mut Json, origin: Option<&Origin>) {
    if let Some(o) = origin {
        error["line"] = json!(o.line);
        error["column"] = json!(o.column);
        if let Some(file) = &o.file {
            error["file"] = json!(file);
        }
    }
}

fn artifact(program: &CoreProgram) -> String {
    serde_json::to_string(&json!({ "format": CORE_FORMAT, "program": program }))
        .expect("core IR serializes")
}

/// A checked program from an artifact or a bare program.
pub(crate) fn load(text: &str) -> Result<CoreProgram, String> {
    let mut json: Json =
        serde_json::from_str(text).map_err(|e| message(format!("invalid JSON: {e}")))?;
    if let Some(format) = json.get("format") {
        if format != CORE_FORMAT {
            return Err(message(format!(
                "unsupported artifact format {format}, expected {CORE_FORMAT}"
            )));
        }
        json = json["program"].take();
    }
    let program: CoreProgram =
        serde_json::from_value(json).map_err(|e| message(format!("not a core IR program: {e}")))?;
    validate_schema(&program, &Registry::builtin()).map_err(|es| {
        errors(
            es.into_iter()
                .map(|e| json!({ "message": e.message, "rule": e.rule }))
                .collect(),
        )
    })?;
    Ok(program)
}

/// Compiles `.sensys` source. `path` names it in rendered errors.
pub fn compile_source(source: &str, path: &str, context: LoweringContext) -> ApiResult {
    match compile_sensys_core_diagnostics(source, context) {
        Ok(program) => Ok(artifact(&program)),
        Err(diagnostics) => Err(errors(
            diagnostics
                .iter()
                .map(|d| {
                    json!({
                        "message": d.message,
                        "line": d.span.line,
                        "column": d.span.column,
                        "file": path,
                        "rendered": d.render(source, path),
                    })
                })
                .collect(),
        )),
    }
}

/// Plans, types and checks a draft program (`core_ir::draft`).
pub fn finish_draft(draft: &str) -> ApiResult {
    let draft: DraftProgram =
        serde_json::from_str(draft).map_err(|e| message(format!("not a draft program: {e}")))?;
    finish(draft, &Registry::builtin())
        .map(|p| artifact(&p))
        .map_err(|es| errors(es.iter().map(draft_error).collect()))
}

fn draft_error(e: &DraftError) -> Json {
    let mut error = json!({ "message": e.message });
    if let Some(rule) = &e.rule {
        error["rule"] = json!(rule);
    }
    if let Some(query) = &e.query {
        error["query"] = json!(query);
    }
    origin_fields(&mut error, e.origin.as_ref());
    error
}

/// The tool-call event kinds for `[{name, args, result}]`.
pub fn tool_event_kinds(tools: &str) -> ApiResult {
    let tools: Vec<ToolSchemaIr> =
        serde_json::from_str(tools).map_err(|e| message(format!("not a tool list: {e}")))?;
    let kinds: Vec<EventKindDecl> = tool_kinds(&tools);
    Ok(serde_json::to_string(&kinds).expect("event kinds serialize"))
}

/// The event kinds of a program: `{tools: [{name, args, result}],
/// messages?, withheld?, context?, judgments?: [{name, question}]}`. The
/// last three add the fields a program that uses them needs
/// (`core_ir::judgments::extra_fields`).
pub fn event_kinds(spec: &str) -> ApiResult {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Spec {
        tools: Vec<ToolSchemaIr>,
        #[serde(default)]
        messages: bool,
        #[serde(default)]
        withheld: bool,
        #[serde(default)]
        context: bool,
        #[serde(default)]
        judgments: Vec<JudgmentDecl>,
    }
    let spec: Spec =
        serde_json::from_str(spec).map_err(|e| message(format!("not an event kind spec: {e}")))?;
    let extra = |kind: &str| extra_fields(kind, spec.withheld, spec.context, &spec.judgments);
    let mut kinds = tool_event_kinds_with(&spec.tools, &|status| extra(status.kind()));
    if spec.messages {
        kinds.push(message_kind(extra(MESSAGE)));
    }
    Ok(serde_json::to_string(&kinds).expect("event kinds serialize"))
}

/// The questions a program asks of a model it does not run, and the events
/// each must be answered on: `[{name, question, on: [{kind, tool?,
/// content}]}]`.
pub fn judgments(program: &str) -> ApiResult {
    Ok(serde_json::to_string(&demands(&load(program)?)).expect("demands serialize"))
}

/// What a program expects of the events it is given, for a host that
/// builds them: `{id, hash, tools: [name], messages, fields: {kind:
/// [name]}, decides: [kind]}`. `hash` is the SHA-256 of the canonical
/// artifact. `fields` lists, per event kind, which of the optional facts
/// the program declares: `withheld`, `context`, `judgments`. A host writes
/// only those. `decides` lists the kinds some rule triggers on: an event of
/// another kind has nothing to decide it and is only recorded.
pub fn shape(program: &str) -> ApiResult {
    let program = load(program)?;
    let optional = ["withheld", crate::core_ir::judgments::CONTEXT, crate::core_ir::judgments::JUDGMENTS];
    let mut fields = serde_json::Map::new();
    let mut tools: Vec<&str> = Vec::new();
    for kind in &program.event_kinds {
        let declared: Vec<&str> =
            kind.fields.iter().map(|f| f.name.as_str()).filter(|name| optional.contains(name)).collect();
        fields.insert(kind.name.clone(), json!(declared));
        if kind.name == crate::core_ir::tools::PROPOSED {
            tools = kind.variants.iter().map(|v| v.key.as_str()).collect();
        }
    }
    let bytes = crate::Compiled(program.clone()).to_cbor().map_err(|e| message(e.to_string()))?;
    Ok(json!({
        "id": program.id,
        "hash": format!("sha256:{}", crate::artifact::sha256_hex(&bytes)),
        "tools": tools,
        "messages": program.event_kinds.iter().any(|k| k.name == MESSAGE),
        "fields": fields,
        "decides": program.rules.iter().map(|r| r.trigger.kind.as_str()).collect::<std::collections::BTreeSet<_>>(),
    })
    .to_string())
}

/// Compile-time warnings: the `CheckReport`, plus its `text`.
pub fn check(program: &str) -> ApiResult {
    let report = crate::check::check_core(&load(program)?, &Registry::builtin());
    let mut json = serde_json::to_value(&report).expect("reports serialize");
    json["text"] = json!(report.render_text());
    Ok(json.to_string())
}

/// One decision: `{event, history?, environment?}` in (see `core_ir::io`),
/// `{outputs, rules, malformed, explanation}` out. The history must be an
/// admitted log; a decided event that cannot follow it is malformed and gets
/// the program's malformed values without any rule running.
pub fn evaluate(program: &str, input: &str) -> ApiResult {
    let program = load(program)?;
    let registry = Registry::builtin();
    let input: Json =
        serde_json::from_str(input).map_err(|e| message(format!("invalid JSON: {e}")))?;
    let result = match decode_input(&program, &input).map_err(message)? {
        Decoded::Malformed(reasons) => {
            encode_evaluation(&program, &registry, None, &malformed(&program, &registry, reasons))
        }
        Decoded::Input(input) => {
            let evaluation = decide(&program, &registry, &input).map_err(|rejected| {
                let reasons: Vec<String> = rejected.reasons.iter().map(|r| r.to_string()).collect();
                message(format!("history[{}]: {}", rejected.index, reasons.join("; ")))
            })?;
            encode_evaluation(&program, &registry, Some(&input.event), &evaluation)
        }
    };
    Ok(result.to_string())
}

/// The registered extensions.
pub fn registry() -> String {
    Registry::builtin().describe().to_string()
}

/// The program without source origins, to compare what front ends built.
pub fn strip_origins(program: &str) -> ApiResult {
    Ok(artifact(&load(program)?.without_origins()))
}

/// The artifact as canonical CBOR.
pub fn to_cbor(program: &str) -> Result<Vec<u8>, String> {
    // Through the typed artifact, never a generic JSON value: the canonical
    // bytes must not depend on how serde_json represents numbers.
    crate::Compiled(load(program)?)
        .to_cbor()
        .map_err(|e| message(e.to_string()))
}
