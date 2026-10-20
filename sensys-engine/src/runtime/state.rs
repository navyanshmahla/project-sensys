//! Per-run kernel state: ordering checks, the RFC 9162 Merkle log over full
//! events, and projected events grouped by `(tool, status)` pattern with join
//! indexes and window-based retention.

use super::eval::{encode_key, resolve};
use super::head::{HeadVerification, HeadVerifier, SignedTreeHead, TreeHead};
use super::ledger::{parse_rfc3339_micros, Malformed};
use super::merkle::{consistency_proof, mth, CompactRange, Hash};
use super::plan::{BucketId, CompiledPlan, KeepSpec};
use super::projection::{project_many, verify, ProjectedEvent};
use super::wire::{KernelWireSnapshot, WireEvent, KERNEL_SNAPSHOT_VERSION};
use super::{KernelError, RuntimeContext};
use crate::artifact::to_canonical_cbor_value;
use crate::ir::{CompiledSenSysBundleIr, ToolCallIr, ToolCallStatus};
use crate::value::JsonValue;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub(crate) struct StoredEvent {
    pub seq: u64,
    pub leaf_index: u64,
    pub ts: i64,
    pub id: Arc<str>,
    pub projected: ProjectedEvent,
    /// Join key per bucket join index (`None` when the path does not resolve).
    pub join_keys: Box<[Option<Box<[u8]>>]>,
}

impl StoredEvent {
    pub fn event(&self) -> &ToolCallIr {
        &self.projected.event
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Bucket {
    /// Retained events in step order; `events[i].seq == first_seq + i`.
    pub events: VecDeque<StoredEvent>,
    pub first_seq: u64,
    /// Per join index: key → seqs in step order.
    pub joins: Vec<HashMap<Box<[u8]>, VecDeque<u64>>>,
}

impl Bucket {
    pub fn get(&self, seq: u64) -> Option<&StoredEvent> {
        seq.checked_sub(self.first_seq)
            .and_then(|offset| self.events.get(offset as usize))
    }
}

#[derive(Debug, Clone)]
pub struct RunState {
    pub(crate) plan: Arc<CompiledPlan>,
    entries: Vec<Hash>,
    range: CompactRange,
    root: Hash,
    /// Hex forms cached for certificates, refreshed on every append.
    root_hex: Arc<str>,
    bundle_hash_hex: Arc<str>,
    tip: Option<StoredEvent>,
    last_step: Option<u64>,
    last_ts: Option<i64>,
    run_id: Option<String>,
    fingerprints: HashSet<u64>,
    pub(crate) buckets: Vec<Bucket>,
}

/// Verifies a projected event against its tree entry; returns its timestamp.
fn verify_wire(entries: &[Hash], wire: &WireEvent, spec: &KeepSpec) -> Result<i64, KernelError> {
    let entry = entries
        .get(wire.leaf_index as usize)
        .ok_or_else(|| KernelError::SnapshotFormat("event leaf index out of range".into()))?;
    if &verify(&wire.projected, spec)? != entry {
        return Err(KernelError::TraceHashMismatch {
            expected: hex::encode(entry),
            actual: format!("event at leaf {}", wire.leaf_index),
        });
    }
    let timestamp = &wire.projected.event.metadata.timestamp;
    parse_rfc3339_micros(timestamp).ok_or_else(|| KernelError::InvalidTimestamp(timestamp.clone()))
}

fn fingerprint(tool_call_id: &str) -> u64 {
    let digest = Sha256::digest(tool_call_id.as_bytes());
    u64::from_be_bytes(digest[..8].try_into().expect("digest has 32 bytes"))
}

impl RunState {
    pub(crate) fn new(plan: Arc<CompiledPlan>) -> Self {
        let buckets = plan
            .buckets
            .iter()
            .map(|spec| Bucket {
                joins: vec![HashMap::new(); spec.joins.len()],
                ..Bucket::default()
            })
            .collect();
        let range = CompactRange::default();
        let root = range.root();
        Self {
            bundle_hash_hex: hex::encode(plan.bundle_hash).into(),
            plan,
            entries: Vec::new(),
            root,
            root_hex: hex::encode(root).into(),
            range,
            tip: None,
            last_step: None,
            last_ts: None,
            run_id: None,
            fingerprints: HashSet::new(),
            buckets,
        }
    }

    pub fn bundle(&self) -> &CompiledSenSysBundleIr {
        &self.plan.bundle
    }

    pub fn bundle_hash(&self) -> String {
        self.bundle_hash_hex.to_string()
    }

    pub fn tree_size(&self) -> u64 {
        self.range.size()
    }

    pub fn root(&self) -> String {
        self.root_hex.to_string()
    }

    fn set_root(&mut self) {
        self.root = self.range.root();
        self.root_hex = hex::encode(self.root).into();
    }

    pub fn tree_head(&self) -> TreeHead {
        TreeHead {
            run_id: self.run_id.clone(),
            bundle_hash: self.bundle_hash(),
            tree_size: self.tree_size(),
            root: self.root(),
        }
    }

    /// RFC 9162 consistency proof from the first `old_size` events to now.
    pub fn consistency_proof(&self, old_size: u64) -> Vec<String> {
        consistency_proof(old_size as usize, &self.entries)
            .iter()
            .map(hex::encode)
            .collect()
    }

    /// Number of projected events currently retained.
    pub fn retained(&self) -> usize {
        self.buckets.iter().map(|bucket| bucket.events.len()).sum()
    }

    pub(crate) fn retained_events(&self) -> impl Iterator<Item = &StoredEvent> {
        let mut events: Vec<&StoredEvent> = self
            .buckets
            .iter()
            .flat_map(|bucket| &bucket.events)
            .collect();
        events.sort_by_key(|event| event.leaf_index);
        events.into_iter()
    }

    fn check_ordering(&self, event: &ToolCallIr) -> Result<i64, Malformed> {
        if let Some(last) = self.last_step {
            if event.step <= last {
                return Err(Malformed::NonMonotonicStep {
                    last,
                    got: event.step,
                });
            }
        }
        if self
            .run_id
            .as_ref()
            .is_some_and(|run_id| run_id != &event.metadata.run_id)
        {
            return Err(Malformed::RunIdMismatch);
        }
        if self
            .fingerprints
            .contains(&fingerprint(&event.tool_call_id))
        {
            return Err(Malformed::DuplicateToolCallId);
        }
        let ts =
            parse_rfc3339_micros(&event.metadata.timestamp).ok_or(Malformed::InvalidTimestamp)?;
        if self.last_ts.is_some_and(|last| ts < last) {
            return Err(Malformed::NonMonotonicTimestamp);
        }
        Ok(ts)
    }

    /// Validates a proposed event and returns its parsed timestamp.
    pub fn check_proposed(&self, event: &ToolCallIr) -> Result<i64, Malformed> {
        if event.status != ToolCallStatus::Proposed {
            return Err(Malformed::NotProposed);
        }
        self.check_ordering(event)
    }

    /// Validates an event for appending without mutating state.
    pub fn check_append(&self, event: &ToolCallIr) -> Result<i64, KernelError> {
        if event.status == ToolCallStatus::Proposed {
            return Err(KernelError::ProposedEventCannotBeAppended);
        }
        self.check_ordering(event).map_err(|reason| match reason {
            Malformed::NotProposed => KernelError::ProposedEventCannotBeAppended,
            Malformed::NonMonotonicStep { last, got } => {
                KernelError::NonMonotonicStep { last, got }
            }
            Malformed::RunIdMismatch => KernelError::RunIdMismatch {
                expected: self.run_id.clone().unwrap_or_default(),
                got: event.metadata.run_id.clone(),
            },
            Malformed::DuplicateToolCallId => {
                KernelError::DuplicateToolCallId(event.tool_call_id.clone())
            }
            Malformed::InvalidTimestamp => {
                KernelError::InvalidTimestamp(event.metadata.timestamp.clone())
            }
            Malformed::NonMonotonicTimestamp => {
                KernelError::NonMonotonicTimestamp(event.metadata.timestamp.clone())
            }
        })
    }

    pub fn append(&mut self, event: &ToolCallIr) -> Result<(), KernelError> {
        let ts = self.check_append(event)?;
        let bucket = self.plan.bucket_of(&event.tool, event.status);
        let core = KeepSpec::core_only();
        let (mut projected, hash) = match bucket {
            Some(bucket) => project_many(event, &[&core, &self.plan.buckets[bucket].keep])?,
            None => project_many(event, &[&core])?,
        };
        let leaf_index = self.range.size();

        self.entries.push(hash);
        self.range.push(&hash);
        self.set_root();
        self.last_step = Some(event.step);
        self.last_ts = Some(ts);
        if self.run_id.is_none() {
            self.run_id = Some(event.metadata.run_id.clone());
        }
        self.fingerprints.insert(fingerprint(&event.tool_call_id));

        let id: Arc<str> = event.tool_call_id.as_str().into();
        if let Some(bucket) = bucket {
            let kept = projected.pop().expect("bucket projection");
            self.insert(bucket, leaf_index, ts, id.clone(), kept);
            self.evict(bucket);
        }
        self.tip = Some(StoredEvent {
            seq: 0,
            leaf_index,
            ts,
            id,
            projected: projected.swap_remove(0),
            join_keys: Box::new([]),
        });
        Ok(())
    }

    fn insert(
        &mut self,
        bucket_id: BucketId,
        leaf_index: u64,
        ts: i64,
        id: Arc<str>,
        projected: ProjectedEvent,
    ) {
        let spec = &self.plan.buckets[bucket_id];
        let join_keys: Box<[Option<Box<[u8]>>]> = spec
            .joins
            .iter()
            .map(|path| {
                resolve(
                    path,
                    &projected.event,
                    Some(&projected.event),
                    &JsonValue::Null,
                )
                .map(|value| {
                    let mut key = Vec::new();
                    encode_key(&value, &mut key);
                    key.into_boxed_slice()
                })
            })
            .collect();

        let bucket = &mut self.buckets[bucket_id];
        let seq = bucket.first_seq + bucket.events.len() as u64;
        for (index, key) in join_keys.iter().enumerate() {
            if let Some(key) = key {
                bucket.joins[index]
                    .entry(key.clone())
                    .or_default()
                    .push_back(seq);
            }
        }
        bucket.events.push_back(StoredEvent {
            seq,
            leaf_index,
            ts,
            id,
            projected,
            join_keys,
        });
    }

    /// Drops events that no requirement on this bucket can reach from any
    /// future proposed event (step > last step, timestamp >= last timestamp).
    pub(crate) fn evict(&mut self, bucket_id: BucketId) {
        let retention = self.plan.buckets[bucket_id].retention;
        if retention.unbounded {
            return;
        }
        let (Some(last_step), Some(last_ts)) = (self.last_step, self.last_ts) else {
            return;
        };
        let bucket = &mut self.buckets[bucket_id];
        while let Some(front) = bucket.events.front() {
            let reachable_by_steps = retention
                .steps
                .is_some_and(|window| last_step + 1 - front.event().step <= window);
            let reachable_by_time = retention
                .micros
                .is_some_and(|window| last_ts - front.ts <= window);
            if reachable_by_steps || reachable_by_time {
                break;
            }
            let evicted = bucket.events.pop_front().expect("front exists");
            bucket.first_seq += 1;
            for (index, key) in evicted.join_keys.iter().enumerate() {
                let Some(key) = key else { continue };
                if let Some(seqs) = bucket.joins[index].get_mut(key) {
                    if seqs.front() == Some(&evicted.seq) {
                        seqs.pop_front();
                    }
                    if seqs.is_empty() {
                        bucket.joins[index].remove(key);
                    }
                }
            }
        }
    }

    pub(crate) fn evict_all(&mut self) {
        for bucket in 0..self.buckets.len() {
            self.evict(bucket);
        }
    }

    pub(crate) fn export(&self, context: &RuntimeContext) -> Result<Vec<u8>, KernelError> {
        let wire_event = |stored: &StoredEvent| WireEvent {
            leaf_index: stored.leaf_index,
            projected: stored.projected.clone(),
        };
        let mut fingerprints: Vec<u64> = self.fingerprints.iter().copied().collect();
        fingerprints.sort_unstable();
        let snapshot = KernelWireSnapshot {
            format: KERNEL_SNAPSHOT_VERSION.into(),
            bundle_hash: self.bundle_hash(),
            bundle: (*self.plan.bundle).clone(),
            context: context.clone(),
            root: self.root(),
            entries: self.entries.concat(),
            fingerprints: fingerprints.iter().flat_map(|f| f.to_be_bytes()).collect(),
            tip: self.tip.as_ref().map(wire_event),
            events: self.retained_events().map(wire_event).collect(),
        };
        to_canonical_cbor_value(&snapshot)
            .map_err(|err| KernelError::Serialization(err.to_string()))
    }

    /// Rebuilds state from a snapshot, verifying every retained field against
    /// the Merkle log and the log against its root.
    pub(crate) fn import(bytes: &[u8]) -> Result<(Self, RuntimeContext), KernelError> {
        let snapshot: KernelWireSnapshot = cbor2::de::from_slice(bytes)
            .map_err(|err| KernelError::SnapshotFormat(err.to_string()))?;
        if snapshot.format != KERNEL_SNAPSHOT_VERSION {
            return Err(KernelError::SnapshotFormat(format!(
                "expected {KERNEL_SNAPSHOT_VERSION}, got {}",
                snapshot.format
            )));
        }
        let plan = Arc::new(CompiledPlan::build(&snapshot.bundle)?);
        let mut state = Self::new(plan);
        if state.bundle_hash() != snapshot.bundle_hash {
            return Err(KernelError::PolicyHashMismatch {
                expected: snapshot.bundle_hash,
                actual: state.bundle_hash(),
            });
        }

        let invalid = |reason: &str| KernelError::SnapshotFormat(reason.into());
        let (entries, entries_rest) = snapshot.entries.as_chunks::<32>();
        let (fingerprints, fingerprints_rest) = snapshot.fingerprints.as_chunks::<8>();
        if !entries_rest.is_empty() || !fingerprints_rest.is_empty() {
            return Err(invalid("truncated hash or fingerprint list"));
        }
        for entry in entries {
            state.entries.push(*entry);
            state.range.push(entry);
        }
        state.set_root();
        if state.root() != snapshot.root {
            return Err(KernelError::TraceHashMismatch {
                expected: snapshot.root,
                actual: state.root(),
            });
        }
        let size = state.entries.len() as u64;
        state.fingerprints = fingerprints
            .iter()
            .map(|bytes| u64::from_be_bytes(*bytes))
            .collect();
        if state.fingerprints.len() as u64 != size {
            return Err(invalid("fingerprint count does not match tree size"));
        }

        match (&snapshot.tip, size) {
            (None, 0) if snapshot.events.is_empty() => {}
            (Some(tip), size) if size > 0 && tip.leaf_index == size - 1 => {
                let ts = verify_wire(&state.entries, tip, &KeepSpec::core_only())?;
                state.last_step = Some(tip.projected.event.step);
                state.last_ts = Some(ts);
                state.run_id = Some(tip.projected.event.metadata.run_id.clone());
                state.tip = Some(StoredEvent {
                    seq: 0,
                    leaf_index: tip.leaf_index,
                    ts,
                    id: tip.projected.event.tool_call_id.as_str().into(),
                    projected: tip.projected.clone(),
                    join_keys: Box::new([]),
                });
            }
            _ => return Err(invalid("missing or misplaced tip event")),
        }

        let mut previous: Option<(u64, u64, i64)> = None;
        for wire in &snapshot.events {
            let event = &wire.projected.event;
            let bucket = state
                .plan
                .bucket_of(&event.tool, event.status)
                .ok_or_else(|| invalid("retained event matches no requirement pattern"))?;
            let ts = verify_wire(&state.entries, wire, &state.plan.buckets[bucket].keep)?;
            if let Some((leaf, step, last_ts)) = previous {
                if wire.leaf_index <= leaf || event.step <= step || ts < last_ts {
                    return Err(invalid("retained events are out of order"));
                }
            }
            if Some(&event.metadata.run_id) != state.run_id.as_ref()
                || state.last_step.is_some_and(|last| event.step > last)
            {
                return Err(invalid("retained event does not belong to this run"));
            }
            previous = Some((wire.leaf_index, event.step, ts));
            state.insert(
                bucket,
                wire.leaf_index,
                ts,
                event.tool_call_id.as_str().into(),
                wire.projected.clone(),
            );
        }
        state.evict_all();
        Ok((state, snapshot.context))
    }

    /// Imports a snapshot and checks it against a trusted signed head.
    pub(crate) fn import_trusted(
        bytes: &[u8],
        trusted: &SignedTreeHead,
        verifier: &dyn HeadVerifier,
    ) -> Result<(Self, RuntimeContext, HeadVerification), KernelError> {
        trusted.verify(verifier)?;
        let (state, context) = Self::import(bytes)?;
        let head = &trusted.head;
        if head.bundle_hash != state.bundle_hash()
            || (head.tree_size > 0 && head.run_id != state.run_id)
        {
            return Err(KernelError::UntrustedSnapshot(
                "snapshot is for a different bundle or run".into(),
            ));
        }
        let verification = match head.tree_size.cmp(&state.tree_size()) {
            std::cmp::Ordering::Equal => {
                let digest_matches = trusted
                    .snapshot_digest
                    .as_ref()
                    .is_none_or(|digest| digest == &hex::encode(Sha256::digest(bytes)));
                if head.root != state.root() || !digest_matches {
                    return Err(KernelError::UntrustedSnapshot(
                        "snapshot does not match the trusted head".into(),
                    ));
                }
                HeadVerification::Exact
            }
            std::cmp::Ordering::Less => {
                if hex::encode(mth(&state.entries[..head.tree_size as usize])) != head.root {
                    return Err(KernelError::UntrustedSnapshot(
                        "snapshot history does not extend the trusted head".into(),
                    ));
                }
                HeadVerification::Extends
            }
            std::cmp::Ordering::Greater => {
                return Err(KernelError::UntrustedSnapshot(
                    "snapshot is older than the trusted head".into(),
                ))
            }
        };
        Ok((state, context, verification))
    }
}
