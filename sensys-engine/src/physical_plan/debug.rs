use super::{planner::build_physical_plan, validate::validate_physical_plan};
use crate::optimizer::search::{optimize, OptimizerOptions};
use crate::LoweringContext;

/// Compile source through optimization and physical planning for inspection.
/// This JSON is an unstable debug report, not a canonical executable artifact.
/// Compiles `.sensys` through core IR and reports the physical plan.
pub fn compile_physical_plan_debug_json(
    source: &str,
    context: LoweringContext,
) -> Result<Vec<u8>, String> {
    crate::Compiled::from_source(source, context)
        .map_err(|e| e.to_string())?
        .plan_debug_json(crate::PlanStage::Physical)
}

pub(crate) fn physical_plan_debug_json(logical: &crate::logical_plan::ir::LogicalProgramPlan) -> Result<Vec<u8>, String> {
    let optimized = optimize(logical, &OptimizerOptions::default()).map_err(|e| e.to_string())?;
    let selected = optimized
        .alternatives
        .last()
        .ok_or("optimizer returned no plan")?;
    let incremental = crate::incremental_plan::build_incremental_plan(&selected.plan)?;
    let physical = build_physical_plan(&incremental).map_err(|e| e.to_string())?;
    validate_physical_plan(&incremental, &physical.plan, physical.mode)
        .map_err(|e| e.to_string())?;
    serde_json::to_vec_pretty(&serde_json::json!({
        "format": "sensys.physical-plan.debug.v1",
        "optimizer": optimized.report,
        "physical": physical,
    }))
    .map_err(|e| e.to_string())
}
