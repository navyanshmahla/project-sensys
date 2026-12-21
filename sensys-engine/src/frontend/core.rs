//! `.sensys` to core IR: parse, validate, then lower (`lower_core.rs`), which
//! finishes a draft program (`core_ir::draft`).

use super::lower_core::lower_core;
use super::{parse_sensys, parse_sensys_all, validate_sensys, validate_sensys_all, CompileError};
use super::LoweringContext;
use crate::core_ir::ir::CoreProgram;
use crate::diagnostic::Diagnostic;

pub(crate) fn compile_sensys_core(
    source: &str,
    ctx: LoweringContext,
) -> Result<CoreProgram, CompileError> {
    let validated = validate_sensys(parse_sensys(source)?)?;
    Ok(lower_core(&validated, ctx, source)?)
}

/// Like `compile_sensys_core`, reporting every error found.
pub(crate) fn compile_sensys_core_diagnostics(
    source: &str,
    ctx: LoweringContext,
) -> Result<CoreProgram, Vec<Diagnostic>> {
    let ast = parse_sensys_all(source)
        .map_err(|e| e.into_iter().map(Diagnostic::from).collect::<Vec<_>>())?;
    let validated = validate_sensys_all(ast)
        .map_err(|e| e.into_iter().map(Diagnostic::from).collect::<Vec<_>>())?;
    lower_core(&validated, ctx, source)
        .map_err(|e| vec![Diagnostic::from(e)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> LoweringContext {
        LoweringContext {
            policy_bundle_id: "b".into(),
            version: "1".into(),
            environment_id: "e".into(),
        }
    }

    #[test]
    fn origins_point_at_the_source() {
        let source = "SENSYS 1
TOOL pay { ARGS { amount: number } RESULT { ok: boolean } }
POLICY cap {
  WHEN pay.PROPOSED WHERE event.args.amount > 0
  LET n = SELECT COUNT() FROM pay.COMPLETED AS p
  REQUIRE n < 3
  ON PASS ALLOW
  ON FAIL BLOCK
}";
        let core = compile_sensys_core(source, ctx()).unwrap();
        let o = core.rules[0].origins.as_ref().unwrap();
        assert_eq!(o.rule.as_ref().unwrap().line, 3);
        assert_eq!(o.filters[0].text, "event.args.amount > 0");
        assert_eq!((o.checks[0].line, o.checks[0].text.as_str()), (6, "n < 3"));
        assert_eq!(o.lets["n"].line, 5);
        assert_eq!(o.fail.as_ref().unwrap().text, "ON FAIL BLOCK");
        let pay = core.event_kinds[0]
            .variants
            .iter()
            .find(|v| v.key == "pay")
            .unwrap();
        assert_eq!(pay.origin.as_ref().unwrap().line, 2);
    }
}
