//! Compiler bridge to incremental algebra. No storage algorithms or runtime ABI.
pub(crate) mod debug;
pub(crate) mod ir;
mod planner;
mod validate;

pub(crate) use planner::build_incremental_plan;
pub(crate) use validate::validate_incremental_plan;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
