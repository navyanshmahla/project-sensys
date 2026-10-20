//! Internal, bounded V2 optimizer. Its output is not a canonical artifact.
pub(crate) mod analysis;
mod incremental;
mod relational;
mod rewrite;
mod scalar;
pub(crate) mod search;
mod walk;

#[cfg(test)]
pub(crate) mod reference;
#[cfg(test)]
mod tests;
