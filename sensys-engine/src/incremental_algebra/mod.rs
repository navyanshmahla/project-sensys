//! Standalone specifications for incremental computation, not a runtime.
//! `incremental_plan` supplies analyzed function contracts and expression bodies;
//! this algebra validates shapes and derives formulas, not scalar semantics.
mod derive;
pub(crate) mod ir;
pub(crate) mod validate;
pub(crate) mod weights;

pub(crate) use derive::derive;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
