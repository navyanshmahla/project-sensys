use super::{planner::build_physical_plan, validate::validate_physical_plan};
use crate::logical_plan::planner::build_logical_plan;
use crate::optimizer::search::{optimize, OptimizerOptions};
use crate::{compile_sensys_source_auto, CompiledSenSysArtifact, LoweringContext};

/// Compile V2 source through optimization and physical planning for inspection.
/// This JSON is an unstable debug report, not a canonical executable artifact.
pub fn compile_physical_plan_debug_json(
    source: &str,
    context: LoweringContext,
) -> Result<Vec<u8>, String> {
    let compiled = compile_sensys_source_auto(source, context).map_err(|e| e.to_string())?;
    let CompiledSenSysArtifact::V2(ir) = compiled else {
        return Err("physical planning requires SENSYS 2 source".into());
    };
    let logical = build_logical_plan(&ir).map_err(|e| e.to_string())?;
    let optimized = optimize(&logical, &OptimizerOptions::default()).map_err(|e| e.to_string())?;
    let selected = optimized
        .alternatives
        .last()
        .ok_or("optimizer returned no plan")?;
    let incremental = crate::incremental_plan::build_incremental_plan(&selected.plan)?;
    let physical = build_physical_plan(&incremental).map_err(|e| e.to_string())?;
    validate_physical_plan(&incremental, &physical.plan, physical.mode)
        .map_err(|e| e.to_string())?;
    serde_json::to_vec_pretty(&serde_json::json!({
        "format": "sensys.physical-plan.debug.v2",
        "optimizer": optimized.report,
        "physical": physical,
    }))
    .map_err(|e| e.to_string())
}
