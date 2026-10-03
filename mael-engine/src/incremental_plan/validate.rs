use super::{build_incremental_plan, ir::IncrementalDataflowPlan};

pub(crate) fn validate_incremental_plan(plan: &IncrementalDataflowPlan) -> Result<(), String> {
    // Rebuild contracts from validated source, rather than trusting serialized
    // totality flags, expression bodies, layouts, or binding identities.
    let expected = build_incremental_plan(&plan.source)?;
    for policy in &plan.policies {
        crate::incremental_algebra::validate::validate(&policy.program)
            .map_err(|e| format!("policy {}: {e}", policy.policy_id))?;
        let Some(original) = expected
            .policies
            .iter()
            .find(|p| p.policy_id == policy.policy_id)
        else {
            return Err(format!("unknown incremental policy {}", policy.policy_id));
        };
        for (index, node) in policy.nodes.iter().enumerate() {
            if original.nodes.get(index) != Some(node) {
                return Err(format!(
                    "policy {} node {}: inconsistent mapping or analysis",
                    policy.policy_id, node.logical.0
                ));
            }
        }
        if original != policy {
            return Err(format!(
                "policy {}: inconsistent graph, expression registry, or bindings",
                policy.policy_id
            ));
        }
    }
    if expected != *plan {
        return Err("inconsistent incremental plan envelope".into());
    }
    Ok(())
}
