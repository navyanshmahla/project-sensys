use super::{build_incremental_plan, validate_incremental_plan};
use crate::optimizer::search::{optimize, OptimizerOptions};
use crate::LoweringContext;

/// Unstable inspection output only; not a canonical or executable artifact.
/// Compiles `.sensys` through core IR and reports the incremental plan.
pub fn compile_incremental_plan_debug_json(
    source: &str,
    context: LoweringContext,
) -> Result<Vec<u8>, String> {
    crate::Compiled::from_source(source, context)
        .map_err(|e| e.to_string())?
        .plan_debug_json(crate::PlanStage::Incremental)
}

pub(crate) fn incremental_plan_debug_json(logical: &crate::logical_plan::ir::LogicalProgramPlan) -> Result<Vec<u8>, String> {
    let optimized = optimize(logical, &OptimizerOptions::default()).map_err(|e| e.to_string())?;
    let selected = optimized
        .alternatives
        .last()
        .ok_or("optimizer returned no plan")?;
    let incremental = build_incremental_plan(&selected.plan)?;
    validate_incremental_plan(&incremental)?;
    serde_json::to_vec_pretty(&serde_json::json!({
        "format": "sensys.incremental-plan.debug.v1", "optimizer": optimized.report, "incremental": incremental,
    })).map_err(|e| e.to_string())
}
