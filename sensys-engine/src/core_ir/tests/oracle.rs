//! The core evaluator as the test oracle for the planners and executors,
//! with results in the shape their suites compare against.

use crate::core_ir::ext::output::decision;
use crate::core_ir::ir::DecisionIr;
use crate::core_ir::plan::to_logical;
use crate::core_ir::tools::tool_input;
use crate::core_ir::{evaluate, evaluate_let, CoreProgram, Registry};
use crate::frontend::{compile_sensys_core, LoweringContext};
use crate::logical_plan::ir::LogicalProgramPlan;
use crate::optimizer::reference::{BindingEvaluation, Evaluation, Input, PolicyEvaluation, Value};

/// Compiles `.sensys` to core IR, panicking on errors.
pub(crate) fn compile(source: &str, ctx: LoweringContext) -> CoreProgram {
    compile_sensys_core(source, ctx).unwrap_or_else(|e| panic!("{e}\n{source}"))
}

/// The logical plan the planners start from.
pub(crate) fn logical(program: &CoreProgram) -> LogicalProgramPlan {
    to_logical(program).unwrap_or_else(|e| panic!("not plannable: {e}"))
}

fn to_decision(value: &Value) -> DecisionIr {
    [
        DecisionIr::Allow,
        DecisionIr::Warn,
        DecisionIr::RequireHumanApproval,
        DecisionIr::Block,
    ]
    .into_iter()
    .find(|d| matches!(value, Value::String(s) if s == decision::value(*d)))
    .unwrap_or_else(|| panic!("`{value:?}` is not a decision"))
}

/// One decision by the core evaluator.
pub(crate) fn evaluate_core(program: &CoreProgram, input: &Input) -> Evaluation {
    let result = evaluate(program, &Registry::builtin(), &tool_input(input));
    Evaluation {
        policies: result
            .rules
            .into_iter()
            .map(|r| PolicyEvaluation {
                policy_id: r.rule_id,
                outcome: r.outcome,
                decision: r.emitted.as_ref().map(to_decision),
                fault: r.fault,
                binding_values: r.let_values,
                binding_presence: r.let_presence,
                binding_evaluations: r.let_evaluations,
            })
            .collect(),
        decision: to_decision(&result.outputs["decision"]),
    }
}

/// One let of rule `rule` forced on its own, with fresh caches.
pub(crate) fn evaluate_core_let(
    program: &CoreProgram,
    rule: usize,
    input: &Input,
    name: &str,
) -> BindingEvaluation {
    let r = evaluate_let(
        &program.rules[rule],
        &Registry::builtin(),
        &tool_input(input),
        name,
    );
    BindingEvaluation {
        value: r.value,
        binding_values: r.let_values,
        binding_presence: r.let_presence,
        binding_evaluations: r.let_evaluations,
    }
}
