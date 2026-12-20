//! `.sensys` to core IR.
//!
//! `.sensys` is a SQL-shaped surface language. Its policies lower to the
//! surface IR (`lower.rs`), whose queries are then planned into core IR
//! operators; source origins come from the AST, so diagnostics need no
//! re-parse. The result passes `validate_schema`.

use super::ast::ProgramAst;
use super::{lower_sensys, parse_sensys, parse_sensys_all, validate_sensys, validate_sensys_all, CompileError};
use super::{LowerError, LoweringContext};
use crate::core_ir::ir::{CoreProgram, Origin, RuleOrigins};
use crate::core_ir::translate::translate_program;
use crate::core_ir::validate::validate_schema;
use crate::core_ir::Registry;
use crate::diagnostic::Diagnostic;
use crate::span::{excerpt, SourceSpan};

pub(crate) fn compile_sensys_core(source: &str, ctx: LoweringContext) -> Result<CoreProgram, CompileError> {
    let ast = parse_sensys(source)?;
    let validated = validate_sensys(ast.clone())?;
    let surface = lower_sensys(validated, ctx)?;
    Ok(to_core(&surface, &ast, source)?)
}

/// Like `compile_sensys_core`, reporting every error found.
pub(crate) fn compile_sensys_core_diagnostics(
    source: &str,
    ctx: LoweringContext,
) -> Result<CoreProgram, Vec<Diagnostic>> {
    let ast = parse_sensys_all(source).map_err(|e| e.into_iter().map(Diagnostic::from).collect::<Vec<_>>())?;
    let validated =
        validate_sensys_all(ast.clone()).map_err(|e| e.into_iter().map(Diagnostic::from).collect::<Vec<_>>())?;
    let surface = lower_sensys(validated, ctx).map_err(|e| vec![Diagnostic::from(e)])?;
    to_core(&surface, &ast, source).map_err(|e| vec![Diagnostic::from(e)])
}

fn to_core(
    surface: &crate::policy_ir::CompiledPolicyProgramIr,
    ast: &ProgramAst,
    source: &str,
) -> Result<CoreProgram, LowerError> {
    let registry = Registry::builtin();
    let fail = |message: String| LowerError {
        message,
        span: ast.span,
    };
    let mut program = translate_program(surface, &registry).map_err(fail)?;
    attach_origins(&mut program, ast, source);
    if let Err(errors) = validate_schema(&program, &registry) {
        let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
        return Err(fail(format!("internal error: lowered program is invalid: {}", errors.join("; "))));
    }
    Ok(program)
}

fn origin(source: &str, span: SourceSpan) -> Origin {
    Origin {
        file: None,
        line: span.line,
        column: span.column,
        text: excerpt(source, span),
    }
}

/// Lowering keeps policies, filters, requirements and bindings 1:1 and in
/// order, so AST spans line up with the IR by index and name.
fn attach_origins(program: &mut CoreProgram, ast: &ProgramAst, source: &str) {
    for (rule, policy) in program.rules.iter_mut().zip(&ast.policies) {
        debug_assert_eq!(rule.id, policy.id);
        rule.origins = Some(RuleOrigins {
            rule: Some(origin(source, policy.span)),
            filters: policy.trigger.filters.iter().map(|f| origin(source, f.span)).collect(),
            checks: policy.requirements.iter().map(|r| origin(source, r.span)).collect(),
            lets: policy
                .bindings
                .iter()
                .map(|b| (b.name.clone(), origin(source, b.span)))
                .collect(),
            pass: Some(origin(source, policy.effects.on_pass_span)),
            fail: Some(origin(source, policy.effects.on_fail_span)),
        });
    }
    for tool in &ast.tools {
        for kind in &mut program.event_kinds {
            if let Some(variant) = kind.variants.iter_mut().find(|v| v.key == tool.name) {
                variant.origin = Some(origin(source, tool.span));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::compile_sensys_source;

    fn ctx() -> LoweringContext {
        LoweringContext {
            policy_bundle_id: "b".into(),
            version: "1".into(),
            environment_id: "e".into(),
        }
    }

    fn docs() -> String {
        let doc = include_str!("../../../internal/docs/sensys-examples.mdx");
        doc.split("```sensys").skip(1).map(|b| b.split("```").next().unwrap()).collect()
    }

    #[test]
    fn same_program_as_the_surface_path_plus_origins() {
        let source = docs();
        let core = compile_sensys_core(&source, ctx()).unwrap();
        let surface = compile_sensys_source(&source, ctx()).unwrap();
        let translated = translate_program(&surface, &Registry::builtin()).unwrap();
        assert_eq!(core.without_origins(), translated);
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
        let pay = core.event_kinds[0].variants.iter().find(|v| v.key == "pay").unwrap();
        assert_eq!(pay.origin.as_ref().unwrap().line, 2);
    }
}
