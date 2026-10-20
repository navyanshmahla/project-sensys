//! Bundle compiled once into the shapes the hot path needs: a trigger map,
//! pre-split paths, join keys, per-pattern buckets with their kept-field spec,
//! and retention windows.

use super::ledger::parse_window_micros;
use super::merkle::Hash;
use super::{DecisionIr, KernelError};
use crate::artifact::to_canonical_cbor;
use crate::ir::{
    CompiledSenSysBundleIr, CountCompareOp, EffectAction, PredicateIr, PredicateOp, Quantifier,
    ScopeIr, ToolCallStatus,
};
use crate::value::{JsonValue, OperandIr};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

pub(crate) type BucketId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Root {
    Event,
    Candidate,
    Env,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Seg {
    pub key: Box<str>,
    /// Array index for this segment (non-empty, ASCII digits only).
    pub index: Option<usize>,
}

/// A path split once at load. `root: None` never resolves.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CPath {
    pub root: Option<Root>,
    pub segs: Box<[Seg]>,
}

impl CPath {
    fn parse(path: &str) -> Self {
        let mut parts = path.split('.');
        let root = match parts.next() {
            Some("event") => Some(Root::Event),
            Some("candidate") => Some(Root::Candidate),
            Some("env") => Some(Root::Env),
            _ => None,
        };
        let segs = parts
            .map(|part| Seg {
                key: part.into(),
                index: (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| part.parse().ok())
                    .flatten(),
            })
            .collect();
        Self { root, segs }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum COperand {
    Const(JsonValue),
    Path(CPath),
}

impl COperand {
    fn compile(operand: &OperandIr) -> Self {
        match operand {
            OperandIr::Const { const_value } => Self::Const(const_value.clone()),
            OperandIr::Path { path } => Self::Path(CPath::parse(path)),
        }
    }

    fn candidate_path(&self) -> Option<&CPath> {
        match self {
            Self::Path(path) if path.root == Some(Root::Candidate) => Some(path),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CPredicate {
    pub left: COperand,
    pub op: PredicateOp,
    pub right: Option<COperand>,
}

impl CPredicate {
    fn compile(predicate: &PredicateIr) -> Self {
        Self {
            left: COperand::compile(&predicate.left),
            op: predicate.op,
            right: predicate.right.as_ref().map(COperand::compile),
        }
    }

    fn operands(&self) -> impl Iterator<Item = &COperand> {
        std::iter::once(&self.left).chain(self.right.as_ref())
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum CScope {
    Before,
    WithinSteps(u64),
    WithinTime(i64),
}

/// `candidate.P == <probe>` where the probe never reads the candidate, so
/// candidates can be looked up by the value at `P`.
#[derive(Debug, Clone)]
pub(crate) struct CJoin {
    /// Index into the bucket's join indexes.
    pub index: usize,
    pub probe: COperand,
}

#[derive(Debug, Clone)]
pub(crate) struct CRequirement {
    pub id: Arc<str>,
    pub quantifier: Quantifier,
    pub scope: CScope,
    pub agents: Option<Box<[Box<str>]>>,
    pub bucket: BucketId,
    pub predicates: Box<[CPredicate]>,
    pub join: Option<CJoin>,
    pub compare: Option<(CountCompareOp, COperand)>,
}

#[derive(Debug, Clone)]
pub(crate) struct CPolicy {
    pub id: Arc<str>,
    pub trigger_where: Box<[CPredicate]>,
    pub requirements: Box<[CRequirement]>,
    pub on_pass: DecisionIr,
    pub on_fail: DecisionIr,
}

/// Which parts of a section (`args`, `result`, `error`) the kernel keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Keep {
    All,
    Keys(BTreeSet<Box<str>>),
}

impl Keep {
    fn none() -> Self {
        Self::Keys(BTreeSet::new())
    }

    fn add(&mut self, key: Option<&str>) {
        match (self, key) {
            (Self::All, _) => {}
            (this, None) => *this = Self::All,
            (Self::Keys(keys), Some(key)) => {
                keys.insert(key.into());
            }
        }
    }

    pub fn keeps(&self, key: &str) -> bool {
        match self {
            Self::All => true,
            Self::Keys(keys) => keys.contains(key),
        }
    }
}

/// Fields kept for events of one `(tool, status)` pattern. Core fields
/// (`tool_call_id`, `step`, `tool`, `status`, `agent_id`, `run_id`,
/// `timestamp`) are always kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeepSpec {
    pub args: Keep,
    pub result: Keep,
    pub error: Keep,
    pub metadata: Keep,
}

impl KeepSpec {
    pub fn core_only() -> Self {
        Self {
            args: Keep::none(),
            result: Keep::none(),
            error: Keep::none(),
            metadata: Keep::none(),
        }
    }

    fn add_candidate_path(&mut self, path: &CPath) {
        let Some(section) = path.segs.first() else {
            return;
        };
        let key = path.segs.get(1).map(|seg| &*seg.key);
        match &*section.key {
            "args" => self.args.add(key),
            "result" => self.result.add(key),
            "error" => self.error.add(key),
            "metadata" => match key {
                Some("agent_id" | "run_id" | "timestamp") | None => {}
                Some(key) => self.metadata.add(Some(key)),
            },
            _ => {}
        }
    }
}

/// How long events in a bucket can still be reached by some requirement.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Retention {
    pub unbounded: bool,
    pub steps: Option<u64>,
    pub micros: Option<i64>,
}

#[derive(Debug, Clone)]
pub(crate) struct BucketSpec {
    pub keep: KeepSpec,
    /// Candidate paths indexed for join lookups.
    pub joins: Vec<CPath>,
    pub retention: Retention,
}

#[derive(Debug)]
pub(crate) struct CompiledPlan {
    pub bundle: Arc<CompiledSenSysBundleIr>,
    pub bundle_hash: Hash,
    pub policies: Box<[CPolicy]>,
    /// Trigger tool → policies it triggers, in bundle order.
    pub triggers: HashMap<Box<str>, Box<[u32]>>,
    pub buckets: Box<[BucketSpec]>,
    /// Pattern tool → bucket per status (`proposed`, `completed`, `failed`).
    bucket_of: HashMap<Box<str>, [Option<BucketId>; 3]>,
    pub unmatched_tool: DecisionIr,
    pub malformed_event: DecisionIr,
}

fn status_slot(status: ToolCallStatus) -> usize {
    match status {
        ToolCallStatus::Proposed => 0,
        ToolCallStatus::Completed => 1,
        ToolCallStatus::Failed => 2,
    }
}

fn effect(effect: EffectAction) -> DecisionIr {
    match effect {
        EffectAction::Allow => DecisionIr::Allow,
        EffectAction::Warn => DecisionIr::Warn,
        EffectAction::RequireHumanApproval => DecisionIr::RequireHumanApproval,
        EffectAction::Block => DecisionIr::Block,
    }
}

fn compile_scope(scope: &ScopeIr) -> Result<CScope, KernelError> {
    match scope {
        ScopeIr::Before { anchor } if anchor == "event.step" => Ok(CScope::Before),
        ScopeIr::WithinSteps { window, anchor } if anchor == "event.step" => {
            Ok(CScope::WithinSteps(*window))
        }
        ScopeIr::WithinTime { window, anchor } if anchor == "event.metadata.timestamp" => {
            parse_window_micros(window)
                .map(CScope::WithinTime)
                .ok_or_else(|| KernelError::InvalidTimeWindow(window.clone()))
        }
        ScopeIr::Before { anchor } => {
            Err(KernelError::UnsupportedScope(format!("before {anchor}")))
        }
        ScopeIr::WithinSteps { anchor, .. } => Err(KernelError::UnsupportedScope(format!(
            "within_steps {anchor}"
        ))),
        ScopeIr::WithinTime { anchor, .. } => Err(KernelError::UnsupportedScope(format!(
            "within_time {anchor}"
        ))),
    }
}

/// First `==` predicate comparing a candidate path to a candidate-free operand.
fn find_join(predicates: &[CPredicate]) -> Option<(CPath, COperand)> {
    predicates.iter().find_map(|predicate| {
        if predicate.op != PredicateOp::Eq {
            return None;
        }
        let right = predicate.right.as_ref()?;
        match (predicate.left.candidate_path(), right.candidate_path()) {
            (Some(path), None) => Some((path.clone(), right.clone())),
            (None, Some(path)) => Some((path.clone(), predicate.left.clone())),
            _ => None,
        }
    })
}

impl CompiledPlan {
    pub fn build(bundle: &CompiledSenSysBundleIr) -> Result<Self, KernelError> {
        let bytes =
            to_canonical_cbor(bundle).map_err(|err| KernelError::Serialization(err.to_string()))?;
        let bundle_hash: Hash = Sha256::digest(&bytes).into();

        let mut bucket_of: HashMap<Box<str>, [Option<BucketId>; 3]> = HashMap::new();
        let mut buckets: Vec<BucketSpec> = Vec::new();
        let mut triggers: HashMap<Box<str>, Vec<u32>> = HashMap::new();
        let mut policies = Vec::with_capacity(bundle.policy_bundle.policies.len());

        for (policy_index, policy) in bundle.policy_bundle.policies.iter().enumerate() {
            let mut requirements = Vec::with_capacity(policy.requirements.len());
            for requirement in &policy.requirements {
                let scope = compile_scope(&requirement.scope)?;
                let predicates: Box<[CPredicate]> =
                    requirement.where_.iter().map(CPredicate::compile).collect();

                let slot = &mut bucket_of
                    .entry(requirement.pattern.tool.as_str().into())
                    .or_default()[status_slot(requirement.pattern.status)];
                let bucket = *slot.get_or_insert_with(|| {
                    buckets.push(BucketSpec {
                        keep: KeepSpec::core_only(),
                        joins: Vec::new(),
                        retention: Retention::default(),
                    });
                    buckets.len() - 1
                });
                let spec = &mut buckets[bucket];

                for path in predicates
                    .iter()
                    .flat_map(CPredicate::operands)
                    .filter_map(COperand::candidate_path)
                {
                    spec.keep.add_candidate_path(path);
                }
                match scope {
                    CScope::Before => spec.retention.unbounded = true,
                    CScope::WithinSteps(window) => {
                        spec.retention.steps = spec.retention.steps.max(Some(window))
                    }
                    CScope::WithinTime(window) => {
                        spec.retention.micros = spec.retention.micros.max(Some(window))
                    }
                }

                let join = find_join(&predicates).map(|(path, probe)| {
                    let index = spec
                        .joins
                        .iter()
                        .position(|existing| existing == &path)
                        .unwrap_or_else(|| {
                            spec.joins.push(path);
                            spec.joins.len() - 1
                        });
                    CJoin { index, probe }
                });

                requirements.push(CRequirement {
                    id: requirement.requirement_id.as_str().into(),
                    quantifier: requirement.quantifier,
                    scope,
                    agents: requirement
                        .agent_ids
                        .as_ref()
                        .map(|agents| agents.iter().map(|agent| agent.as_str().into()).collect()),
                    bucket,
                    predicates,
                    join,
                    compare: requirement
                        .compare
                        .as_ref()
                        .map(|compare| (compare.op, COperand::compile(&compare.right))),
                });
            }

            triggers
                .entry(policy.trigger.tool.as_str().into())
                .or_default()
                .push(policy_index as u32);
            policies.push(CPolicy {
                id: policy.policy_id.as_str().into(),
                trigger_where: policy
                    .trigger
                    .where_
                    .iter()
                    .map(CPredicate::compile)
                    .collect(),
                requirements: requirements.into(),
                on_pass: effect(policy.effect.on_pass),
                on_fail: effect(policy.effect.on_fail),
            });
        }

        Ok(Self {
            bundle: Arc::new(bundle.clone()),
            bundle_hash,
            policies: policies.into(),
            triggers: triggers
                .into_iter()
                .map(|(tool, policies)| (tool, policies.into()))
                .collect(),
            buckets: buckets.into(),
            bucket_of,
            unmatched_tool: bundle.runtime_defaults.unmatched_tool.into(),
            malformed_event: bundle.runtime_defaults.malformed_event.into(),
        })
    }

    pub fn bucket_of(&self, tool: &str, status: ToolCallStatus) -> Option<BucketId> {
        self.bucket_of.get(tool)?[status_slot(status)]
    }

    pub fn triggered(&self, tool: &str) -> &[u32] {
        self.triggers.get(tool).map_or(&[], |policies| policies)
    }
}
