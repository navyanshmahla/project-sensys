//! Internal, bounded optimizer. Its output is not a canonical artifact.
pub(crate) mod analysis;
mod incremental;
mod relational;
mod rewrite;
mod scalar;
pub(crate) mod search;
mod walk;

/// Test-only interpreters; the scalar value semantics (`reference::value`)
/// are also used by `check` for constant folding.
pub(crate) mod reference;
#[cfg(test)]
mod tests;
