use super::{build_incremental_plan, validate_incremental_plan};
use crate::logical_plan::planner::build_logical_plan;
use crate::optimizer::search::{optimize, OptimizerOptions};
use crate::{compile_sensys_v2_source, LoweringContext};

/// Unstable inspection output only; not a canonical or executable artifact.
pub fn compile_incremental_plan_debug_json(
    source: &str,
    context: LoweringContext,
) -> Result<Vec<u8>, String> {
    let ir = compile_sensys_v2_source(source, context).map_err(|e| e.to_string())?;
    let logical = build_logical_plan(&ir).map_err(|e| e.to_string())?;
    let optimized = optimize(&logical, &OptimizerOptions::default()).map_err(|e| e.to_string())?;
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
