use sensys_engine::{
    compile_incremental_plan_debug_json, compile_sensys_diagnostics, render_diagnostics,
    compile_physical_plan_debug_json, sha256_hex, to_canonical_cbor, to_debug_json,
    LoweringContext,
};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

fn main() {
    match run() {
        Ok(code) => process::exit(code),
        Err(err) => {
            eprintln!("error: {err}");
            process::exit(1);
        }
    }
}

/// Exit codes: 0 success, 1 error (or warnings with `compile --deny-warnings`),
/// 2 `check` found warnings.
fn run() -> Result<i32, String> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(usage());
    };

    match command.as_str() {
        "compile" => compile(args.collect()),
        "plan" => plan(args.collect()).map(|_| 0),
        "hash" => hash(args.collect()).map(|_| 0),
        "check" => check(args.collect()),
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            Ok(0)
        }
        _ => Err(usage()),
    }
}

fn check(args: Vec<String>) -> Result<i32, String> {
    use sensys_engine::check::check_compiled;
    let mut input = None;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--format" => {
                index += 1;
                json = match value_arg(&args, index, "--format")?.as_str() {
                    "json" => true,
                    "text" => false,
                    other => {
                        return Err(format!("unknown format `{other}`; expected `text` or `json`"))
                    }
                };
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown option `{value}`\n\n{}", usage()));
            }
            value => {
                if input.is_some() {
                    return Err(format!("unexpected argument `{value}`\n\n{}", usage()));
                }
                input = Some(PathBuf::from(value));
            }
        }
        index += 1;
    }
    let input = input.ok_or_else(usage)?;
    let source = fs::read_to_string(&input)
        .map_err(|err| format!("failed to read `{}`: {err}", input.display()))?;
    let ctx = LoweringContext {
        policy_bundle_id: infer_bundle_id(&input),
        version: "0.1.0".into(),
        environment_id: "default".into(),
    };
    let Some(compiled) = compile_or_report(&source, &input, ctx) else {
        return Ok(1);
    };
    let report = check_compiled(&compiled, &source);
    if json {
        let bytes = serde_json::to_string_pretty(&report).map_err(|err| err.to_string())?;
        println!("{bytes}");
    } else {
        print!("{}", report.render_text());
    }
    Ok(if report.findings.is_empty() { 0 } else { 2 })
}

/// Compiles `source`, or prints every error (rustc-style, to stderr) and
/// returns `None`.
fn compile_or_report(source: &str, path: &Path, ctx: LoweringContext) -> Option<sensys_engine::CompiledPolicyProgramIr> {
    match compile_sensys_diagnostics(source, ctx) {
        Ok(compiled) => Some(compiled),
        Err(diagnostics) => {
            eprint!("{}", render_diagnostics(&diagnostics, source, &path.display().to_string()));
            None
        }
    }
}

fn compile(args: Vec<String>) -> Result<i32, String> {
    let mut input = None;
    let mut output = None;
    let mut bundle_id = None;
    let mut version = "0.1.0".to_string();
    let mut environment_id = "default".to_string();
    let mut format = OutputFormat::Json;
    let mut print_hash = false;
    let mut deny_warnings = false;

    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--out" | "-o" => {
                index += 1;
                output = Some(PathBuf::from(value_arg(&args, index, "--out")?));
            }
            "--bundle-id" => {
                index += 1;
                bundle_id = Some(value_arg(&args, index, "--bundle-id")?);
            }
            "--version" => {
                index += 1;
                version = value_arg(&args, index, "--version")?;
            }
            "--environment-id" => {
                index += 1;
                environment_id = value_arg(&args, index, "--environment-id")?;
            }
            "--format" => {
                index += 1;
                format = parse_format(&value_arg(&args, index, "--format")?)?;
            }
            "--print-hash" => {
                print_hash = true;
            }
            "--deny-warnings" => {
                deny_warnings = true;
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown option `{value}`\n\n{}", usage()));
            }
            value => {
                if input.is_some() {
                    return Err(format!("unexpected argument `{value}`\n\n{}", usage()));
                }
                input = Some(PathBuf::from(value));
            }
        }
        index += 1;
    }

    let input = input.ok_or_else(usage)?;
    let source = fs::read_to_string(&input)
        .map_err(|err| format!("failed to read `{}`: {err}", input.display()))?;

    let ctx = LoweringContext {
        policy_bundle_id: bundle_id.unwrap_or_else(|| infer_bundle_id(&input)),
        version,
        environment_id,
    };

    let compiled = match compile_or_report(&source, &input, ctx) {
        Some(compiled) => compiled,
        None => return Ok(1),
    };
    // Warnings go to stderr so the artifact on stdout stays machine-readable.
    let warnings = sensys_engine::check::check_compiled(&compiled, &source);
    if !warnings.findings.is_empty() {
        eprint!("{}", warnings.render_text());
        if deny_warnings {
            eprintln!("error: refusing to write the artifact: warnings are denied (--deny-warnings)");
            return Ok(1);
        }
    }
    let artifact = match format {
        OutputFormat::Json => {
            to_debug_json(&compiled).map_err(|err| format!("failed to serialize JSON: {err}"))?
        }
        OutputFormat::Cbor => to_canonical_cbor(&compiled)
            .map_err(|err| format!("failed to serialize canonical CBOR: {err}"))?,
    };

    if format == OutputFormat::Cbor && output.is_none() {
        return Err(
            "CBOR output requires `--out`; refusing to write binary bytes to stdout".into(),
        );
    }

    if let Some(output) = output {
        fs::write(&output, &artifact)
            .map_err(|err| format!("failed to write `{}`: {err}", output.display()))?;
    } else {
        print!("{}", String::from_utf8_lossy(&artifact));
    }

    if print_hash {
        println!("sha256:{}", sha256_hex(&artifact));
    }

    Ok(0)
}

fn plan(args: Vec<String>) -> Result<(), String> {
    let mut input = None;
    let mut output = None;
    let mut stage = "physical".to_string();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--stage" => {
                index += 1;
                stage = value_arg(&args, index, "--stage")?;
                if !matches!(stage.as_str(), "physical" | "incremental") {
                    return Err(format!(
                        "unknown plan stage `{stage}`; expected `physical` or `incremental`"
                    ));
                }
            }
            "--out" | "-o" => {
                index += 1;
                output = Some(PathBuf::from(value_arg(&args, index, "--out")?));
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown option `{value}`\n\n{}", usage()));
            }
            value => {
                if input.is_some() {
                    return Err(format!("unexpected argument `{value}`\n\n{}", usage()));
                }
                input = Some(PathBuf::from(value));
            }
        }
        index += 1;
    }
    let input = input.ok_or_else(usage)?;
    let source = fs::read_to_string(&input)
        .map_err(|err| format!("failed to read `{}`: {err}", input.display()))?;
    let compile = if stage == "incremental" {
        compile_incremental_plan_debug_json
    } else {
        compile_physical_plan_debug_json
    };
    let report = compile(
        &source,
        LoweringContext {
            policy_bundle_id: infer_bundle_id(&input),
            version: "0.1.0".into(),
            environment_id: "default".into(),
        },
    )?;
    if let Some(output) = output {
        fs::write(&output, report)
            .map_err(|err| format!("failed to write `{}`: {err}", output.display()))?;
    } else {
        println!("{}", String::from_utf8_lossy(&report));
    }
    Ok(())
}

fn hash(args: Vec<String>) -> Result<(), String> {
    if args.len() != 1 {
        return Err(usage());
    }

    let path = PathBuf::from(&args[0]);
    let bytes =
        fs::read(&path).map_err(|err| format!("failed to read `{}`: {err}", path.display()))?;

    println!("sha256:{}", sha256_hex(&bytes));
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Json,
    Cbor,
}

fn parse_format(value: &str) -> Result<OutputFormat, String> {
    match value {
        "json" => Ok(OutputFormat::Json),
        "cbor" => Ok(OutputFormat::Cbor),
        _ => Err(format!(
            "unknown format `{value}`; expected `json` or `cbor`"
        )),
    }
}

fn value_arg(args: &[String], index: usize, flag: &str) -> Result<String, String> {
    args.get(index)
        .cloned()
        .ok_or_else(|| format!("missing value for `{flag}`\n\n{}", usage()))
}

fn infer_bundle_id(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("sensys_bundle")
        .to_string()
}

fn usage() -> String {
    r#"Usage:
  sensys compile <path.sensys> [--format json|cbor] [--out compiled.json|compiled.sensysc] [--bundle-id id] [--version version] [--environment-id id] [--print-hash] [--deny-warnings]
  sensys hash <artifact>
  sensys plan <path.sensys> [--stage physical|incremental] [--out plan.json]
  sensys check <path.sensys> [--format text|json]

Defaults:
  --format          json
  --bundle-id       file stem
  --version         0.1.0
  --environment-id  default

Notes:
  cbor output is canonical CBOR and requires --out.
  plan compiles SENSYS 1 into an unstable physical-plan debug report; it does not execute events.
  errors are printed to stderr with the source line and suggestions; they exit 1.
  compile prints policy warnings (dead, covered, never-passing, never-failing, conflicting or duplicate
  policies; unguarded tools, unknown agents, unused bindings) to stderr; with --deny-warnings it exits 1
  and writes no artifact when there are any.
  check prints only the warnings (text or json) and exits 2 when there are any.
"#
    .trim()
    .to_string()
}
