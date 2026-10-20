use super::{derive, ir::*};

/// Re-derivation detects a damaged formula graph. This checks structural and
/// algebraic contracts, not the truth of externally supplied function contracts.
pub(crate) fn validate(program: &Program) -> Result<(), String> {
    let expected = derive(&program.source)?;
    if &expected != program {
        return Err("formula does not match its source operator contracts".into());
    }
    Ok(())
}
