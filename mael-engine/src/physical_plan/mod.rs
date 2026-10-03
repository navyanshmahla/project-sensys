//! Deterministic V2 physical planning. This module describes programs and state;
//! it neither processes EventIR nor implements a runtime kernel.
pub(crate) mod dataflow;
pub(crate) mod debug;
mod eligibility;
pub(crate) mod ir;
pub(crate) mod planner;
pub(crate) mod validate;

#[cfg(test)]
mod execution_tests;
#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod report_tests;
#[cfg(test)]
mod scaling_tests;
#[cfg(test)]
mod test_executor;
#[cfg(test)]
mod tests;
