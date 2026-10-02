use mael_engine::{
    compile_mael_source_auto, sha256_hex, to_canonical_cbor, to_debug_json, LoweringContext,
};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(usage());
    };

    match command.as_str() {
        "compile" => compile(args.collect()),
        "hash" => hash(args.collect()),
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            Ok(())
        }
        _ => Err(usage()),
    }
}

fn compile(args: Vec<String>) -> Result<(), String> {
    let mut input = None;
    let mut output = None;
    let mut bundle_id = None;
    let mut version = "0.1.0".to_string();
    let mut environment_id = "default".to_string();
    let mut format = OutputFormat::Json;
    let mut print_hash = false;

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

    let compiled = compile_mael_source_auto(&source, ctx).map_err(|err| err.to_string())?;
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
        .unwrap_or("mael_bundle")
        .to_string()
}

fn usage() -> String {
    r#"Usage:
  mael compile <path.mael> [--format json|cbor] [--out compiled.json|compiled.maelc] [--bundle-id id] [--version version] [--environment-id id] [--print-hash]
  mael hash <artifact>

Defaults:
  --format          json
  --bundle-id       file stem
  --version         0.1.0
  --environment-id  default

Notes:
  cbor output is canonical CBOR and requires --out.
"#
    .trim()
    .to_string()
}
