//! `.sensys` to core IR: parse, validate, lower (`lower_core.rs`), then
//! `validate_schema`.

use super::lower_core::lower_core;
use super::{parse_sensys, parse_sensys_all, validate_sensys, validate_sensys_all, CompileError};
use super::{LowerError, LoweringContext};
use crate::core_ir::ir::CoreProgram;
use crate::core_ir::validate::validate_schema;
use crate::core_ir::Registry;
use crate::diagnostic::Diagnostic;
use crate::span::SourceSpan;

pub(crate) fn compile_sensys_core(source: &str, ctx: LoweringContext) -> Result<CoreProgram, CompileError> {
    #[cfg(test)]
    tests::cross_check(source, &ctx);
    let validated = validate_sensys(parse_sensys(source)?)?;
    Ok(checked(lower_core(&validated, ctx, source)?)?)
}

/// Like `compile_sensys_core`, reporting every error found.
pub(crate) fn compile_sensys_core_diagnostics(
    source: &str,
    ctx: LoweringContext,
) -> Result<CoreProgram, Vec<Diagnostic>> {
    let ast = parse_sensys_all(source).map_err(|e| e.into_iter().map(Diagnostic::from).collect::<Vec<_>>())?;
    let validated = validate_sensys_all(ast).map_err(|e| e.into_iter().map(Diagnostic::from).collect::<Vec<_>>())?;
    lower_core(&validated, ctx, source).and_then(checked).map_err(|e| vec![Diagnostic::from(e)])
}

/// Lowering bugs surface as an internal error, never as an invalid program.
fn checked(program: CoreProgram) -> Result<CoreProgram, LowerError> {
    match validate_schema(&program, &Registry::builtin()) {
        Ok(()) => Ok(program),
        Err(errors) => {
            let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
            Err(LowerError {
                message: format!("internal error: lowered program is invalid: {}", errors.join("; ")),
                span: SourceSpan { line: 1, column: 1, start: 0, end: 0 },
            })
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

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

    /// Nodes renumbered in order: the old path kept the logical planner's
    /// ids, which skip the temporal filters merged into scans.
    pub(super) fn renumbered(mut program: CoreProgram) -> CoreProgram {
        use crate::core_ir::ir::{Node, NodeId, Op};
        for rule in &mut program.rules {
            let map: std::collections::BTreeMap<NodeId, NodeId> =
                rule.nodes.iter().enumerate().map(|(i, n)| (n.id, NodeId(i as u32))).collect();
            let m = |id: &mut NodeId| *id = map[id];
            for Node { id, op } in &mut rule.nodes {
                m(id);
                match op {
                    Op::Scan { .. } | Op::LetRef { .. } => {}
                    Op::Join { left, right, .. } => {
                        m(left);
                        m(right);
                    }
                    Op::Filter { input, .. }
                    | Op::Aggregate { input, .. }
                    | Op::Sort { input, .. }
                    | Op::Limit { input, .. }
                    | Op::TopK { input, .. }
                    | Op::Project { input, .. }
                    | Op::Distinct { input }
                    | Op::Materialize { input, .. } => m(input),
                }
            }
            for l in &mut rule.lets {
                m(&mut l.root);
            }
        }
        program
    }

    /// The new lowering against the old path (PolicyIR, the logical
    /// planner, then the translator), on any source a test compiles: the
    /// same program, and the same sources rejected. Runs inside both compile
    /// entry points under test, so every suite exercises it.
    pub(crate) fn cross_check(source: &str, ctx: &LoweringContext) {
        use crate::frontend::lower_sensys;
        let Ok(validated) = parse_sensys(source).map_err(drop).and_then(|a| validate_sensys(a).map_err(drop)) else {
            return;
        };
        let new = lower_core(&validated, ctx.clone(), source).and_then(checked).map(|p| renumbered(p.without_origins()));
        let old = lower_sensys(validated, ctx.clone())
            .map_err(|e| e.to_string())
            .and_then(|s| crate::core_ir::translate::translate_program(&s, &Registry::builtin()))
            .map(renumbered);
        match (new, old) {
            (Ok(new), Ok(old)) => assert_eq!(new, old, "new lowering differs from the old path\n{source}"),
            (Err(_), Err(_)) => {}
            (new, old) => panic!(
                "new lowering {}, old path {}\n{source}",
                if new.is_ok() { "accepts" } else { "rejects" },
                if old.is_ok() { "accepts" } else { "rejects" }
            ),
        }
    }

    #[test]
    fn same_program_as_the_old_path() {
        cross_check(&docs(), &ctx());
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
