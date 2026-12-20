use super::*;
use crate::incremental_plan::test_support::project_fields;
use crate::optimizer::reference::value::binary;
use crate::core_ir::ir::BinaryOpIr;
use std::collections::VecDeque;

/// A retained source row with its ordering keys lifted out of the payload so
/// window bounds are found by binary search instead of per-row path reads.
/// `time_hi` is the running maximum timestamp within the bucket: steps are
/// admitted in order but wall-clock timestamps may interleave (multi-agent
/// histories), so `time_hi` is the monotone key, and `time <= time_hi`.
#[derive(Clone)]
pub(super) struct Stored {
    pub step: u64,
    pub time: BigInt,
    pub time_hi: BigInt,
    pub row: Row,
}

/// Step-ordered rows; `head` marks rows expired by the retention window.
#[derive(Clone, Default)]
pub(super) struct Bucket {
    items: Vec<Stored>,
    head: usize,
}

impl Bucket {
    fn push(&mut self, step: u64, time: BigInt, row: Row) {
        debug_assert!(self.items.last().is_none_or(|last| last.step < step));
        let time_hi = match self.items.last() {
            Some(last) if last.time_hi > time => last.time_hi.clone(),
            _ => time.clone(),
        };
        self.items.push(Stored {
            step,
            time,
            time_hi,
            row,
        });
    }
    pub fn live(&self) -> &[Stored] {
        &self.items[self.head..]
    }
    /// Expire rows dead under every present bound: `step < step_before` and
    /// `time_hi < time_before` (hence `time < time_before`). Both keys are
    /// monotone, so dead rows form a prefix. Compacts once half is dead.
    fn evict(&mut self, step_before: Option<u64>, time_before: Option<&BigInt>) -> usize {
        if step_before.is_none() && time_before.is_none() {
            return 0;
        }
        let mut evicted = 0;
        while let Some(item) = self.items.get(self.head) {
            let expired = step_before.is_none_or(|b| item.step < b)
                && time_before.is_none_or(|b| item.time_hi < *b);
            if !expired {
                break;
            }
            self.head += 1;
            evicted += 1;
        }
        if self.head >= 32 && self.head * 2 >= self.items.len() {
            self.items.drain(..self.head);
            self.head = 0;
        }
        evicted
    }
}

/// Which ordering key a window store expires on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyKind {
    Step,
    Time,
}

/// Keyed buckets plus an expiry index on each bucket's oldest live key, so
/// buckets that stop receiving events are still expired (O(log K) each)
/// instead of lingering until touched.
#[derive(Clone, Default)]
pub(super) struct KeyedBuckets {
    buckets: HashMap<Vec<Value>, Bucket>,
    by_oldest: BTreeMap<(BigInt, Vec<Value>), ()>,
}

impl KeyedBuckets {
    pub fn get(&self, key: &[Value]) -> Option<&Bucket> {
        self.buckets.get(key)
    }
    pub fn live_rows(&self) -> usize {
        self.buckets.values().map(|b| b.live().len()).sum()
    }
    fn oldest_key(bucket: &Bucket, kind: KeyKind) -> Option<BigInt> {
        bucket.live().first().map(|s| match kind {
            KeyKind::Step => BigInt::from(s.step),
            KeyKind::Time => s.time_hi.clone(),
        })
    }
    fn push(&mut self, key: Vec<Value>, kind: KeyKind, step: u64, time: BigInt, row: Row) {
        let bucket = self.buckets.entry(key.clone()).or_default();
        let was_empty = bucket.live().is_empty();
        bucket.push(step, time, row);
        if was_empty {
            self.by_oldest
                .insert((Self::oldest_key(bucket, kind).unwrap(), key), ());
        }
    }
    /// Expire every bucket whose oldest live row is dead. Returns
    /// (rows evicted, buckets visited).
    fn sweep(
        &mut self,
        kind: KeyKind,
        step_before: Option<u64>,
        time_before: Option<&BigInt>,
    ) -> (usize, usize) {
        let bound = match kind {
            KeyKind::Step => step_before.map(BigInt::from),
            KeyKind::Time => time_before.cloned(),
        };
        let Some(bound) = bound else {
            return (0, 0);
        };
        let candidates: Vec<_> = self
            .by_oldest
            .range(..(bound, Vec::new()))
            .map(|(k, _)| k.clone())
            .collect();
        let (mut evicted, visited) = (0, candidates.len());
        for entry in candidates {
            self.by_oldest.remove(&entry);
            let key = entry.1;
            let Some(bucket) = self.buckets.get_mut(&key) else {
                continue;
            };
            evicted += bucket.evict(step_before, time_before);
            match Self::oldest_key(bucket, kind) {
                Some(oldest) => {
                    self.by_oldest.insert((oldest, key), ());
                }
                None => {
                    self.buckets.remove(&key);
                }
            }
        }
        (evicted, visited)
    }
}

/// A sliding-window aggregate group: the running accumulator plus the
/// in-window rows' (ordering key, arguments). The key is the step for
/// `WITHIN n STEPS` and the timestamp for `WITHIN duration`; the deque is kept
/// sorted by it (late timestamps insert from the back), so expiry is a prefix.
#[derive(Clone, Default)]
pub(super) struct WindowAccumulator {
    accumulator: Accumulator,
    pub items: VecDeque<(BigInt, Vec<Value>)>,
}

impl WindowAccumulator {
    fn insert(&mut self, kinds: &[AggregateIr], key: BigInt, args: Vec<Value>) -> Result<()> {
        self.accumulator.update(kinds, &args, &1.into())?;
        let at = self.items.partition_point(|(k, _)| *k <= key);
        self.items.insert(at, (key, args));
        Ok(())
    }
    fn newest(&self) -> Option<&BigInt> {
        self.items.back().map(|(k, _)| k)
    }
    /// Permanently retract rows with `key < before`.
    fn expire(&mut self, kinds: &[AggregateIr], before: &BigInt) -> Result<usize> {
        let mut expired = 0;
        while let Some((key, args)) = self.items.front() {
            if key >= before {
                break;
            }
            let args = args.clone();
            self.accumulator.update(kinds, &args, &BigInt::from(-1))?;
            self.items.pop_front();
            expired += 1;
        }
        Ok(expired)
    }
    /// The accumulator as seen from a decision: rows with `key < before` or
    /// `key > until` are retracted on a copy. A proposal is hypothetical, so
    /// later appends may precede it; only watermark bounds are permanent.
    fn view(
        &self,
        kinds: &[AggregateIr],
        before: &BigInt,
        until: Option<&BigInt>,
    ) -> Result<Option<Accumulator>> {
        let lo = self.items.partition_point(|(k, _)| k < before);
        let hi = match until {
            Some(until) => self.items.partition_point(|(k, _)| k <= until),
            None => self.items.len(),
        };
        if lo >= hi {
            return Ok(None);
        }
        let mut view = self.accumulator.clone();
        for (_, args) in self.items.range(..lo).chain(self.items.range(hi..)) {
            view.update(kinds, args, &BigInt::from(-1))?;
        }
        Ok(Some(view))
    }
}

/// One partition of a windowed summary: its groups plus an index on each
/// group's newest key, so reads visit only groups that may have live rows and
/// fully expired groups are dropped without touching the rest.
#[derive(Clone, Default)]
pub(super) struct WindowPartition {
    pub groups: HashMap<Vec<Value>, WindowAccumulator>,
    by_newest: BTreeMap<(BigInt, Vec<Value>), ()>,
}

impl WindowPartition {
    fn insert(
        &mut self,
        kinds: &[AggregateIr],
        group: Vec<Value>,
        key: BigInt,
        args: Vec<Value>,
    ) -> Result<()> {
        let acc = self.groups.entry(group.clone()).or_default();
        if let Some(newest) = acc.newest() {
            self.by_newest.remove(&(newest.clone(), group.clone()));
        }
        acc.insert(kinds, key, args)?;
        self.by_newest
            .insert((acc.newest().unwrap().clone(), group), ());
        Ok(())
    }
    /// Drop groups whose newest key is dead; expire the prefix of `touched`.
    fn expire(
        &mut self,
        kinds: &[AggregateIr],
        before: &BigInt,
        touched: &[Value],
    ) -> Result<usize> {
        let mut expired = 0;
        let dead: Vec<_> = self
            .by_newest
            .range(..(before.clone(), Vec::new()))
            .map(|(k, _)| k.clone())
            .collect();
        for entry in dead {
            self.by_newest.remove(&entry);
            if let Some(acc) = self.groups.remove(&entry.1) {
                expired += acc.items.len();
            }
        }
        if let Some(acc) = self.groups.get_mut(touched) {
            expired += acc.expire(kinds, before)?;
        }
        Ok(expired)
    }
    fn newest(&self) -> Option<&BigInt> {
        self.by_newest.last_key_value().map(|((k, _), _)| k)
    }
    /// Groups whose newest key is at least `before`, in group-key order.
    fn live(&self, before: &BigInt) -> impl Iterator<Item = (&Vec<Value>, &WindowAccumulator)> {
        self.by_newest
            .range((before.clone(), Vec::new())..)
            .map(|((_, group), _)| (group, &self.groups[group]))
    }
}

/// All partitions of a windowed summary plus an index on each partition's
/// newest key, so partitions (customers) that stop receiving events are
/// dropped whole once every group in them is dead, without touching the rest.
#[derive(Clone, Default)]
pub(super) struct WindowStore {
    pub partitions: HashMap<Vec<Value>, WindowPartition>,
    by_newest: BTreeMap<(BigInt, Vec<Value>), ()>,
}

impl WindowStore {
    pub fn get(&self, partition: &[Value]) -> Option<&WindowPartition> {
        self.partitions.get(partition)
    }
    pub fn live_rows(&self) -> usize {
        self.partitions
            .values()
            .flat_map(|p| p.groups.values())
            .map(|g| g.items.len())
            .sum()
    }
    /// Insert into `partition`, expire within it, then drop every partition
    /// whose newest key is below `before`. Returns (rows expired, partitions visited).
    fn insert(
        &mut self,
        kinds: &[AggregateIr],
        partition: Vec<Value>,
        group: Vec<Value>,
        key: BigInt,
        args: Vec<Value>,
        before: Option<&BigInt>,
    ) -> Result<(usize, usize)> {
        let part = self.partitions.entry(partition.clone()).or_default();
        if let Some(newest) = part.newest() {
            self.by_newest.remove(&(newest.clone(), partition.clone()));
        }
        part.insert(kinds, group.clone(), key, args)?;
        let mut expired = 0;
        if let Some(before) = before {
            expired += part.expire(kinds, before, &group)?;
        }
        // A batch's watermark can already put this event beyond the window
        // (a later event in the same batch jumped ahead): then nothing lives.
        match part.newest() {
            Some(newest) => {
                self.by_newest.insert((newest.clone(), partition), ());
            }
            None => {
                self.partitions.remove(&partition);
            }
        }
        let Some(before) = before else {
            return Ok((expired, 0));
        };
        let dead: Vec<_> = self
            .by_newest
            .range(..(before.clone(), Vec::new()))
            .map(|(k, _)| k.clone())
            .collect();
        let visited = dead.len();
        for entry in dead {
            self.by_newest.remove(&entry);
            if let Some(part) = self.partitions.remove(&entry.1) {
                expired += part.groups.values().map(|g| g.items.len()).sum::<usize>();
            }
        }
        Ok((expired, visited))
    }
}

fn scope_kind(scope: &LogicalTemporalScope) -> KeyKind {
    match scope {
        LogicalTemporalScope::WithinDuration { .. } => KeyKind::Time,
        _ => KeyKind::Step,
    }
}

/// A temporal scope with its decision-time operands resolved once per read.
enum Resolved {
    /// `step < anchor`; the anchor is any ordered-comparable value, as in the
    /// reference `binary` semantics.
    Before(Value),
    WithinSteps(i128),
    WithinDuration(BigInt),
}

impl Executor {
    fn scan_layout(&self, state: &StateDeclaration) -> RowLayout {
        RowLayout {
            columns: vec![Column::Alias {
                name: state.alias.clone(),
                source: state.source_scan,
                identity: 0,
                raw: true,
            }],
            identity_width: 1,
        }
    }

    /// Permanent expiry bounds after admitting `event`: steps relative to the
    /// newest step; time relative to the watermark minus the allowed lateness
    /// (no time bound when lateness is unbounded).
    fn expiry_bounds(
        &self,
        event: &Event,
        steps: Option<u64>,
        width: Option<&BigInt>,
    ) -> (Option<u64>, Option<BigInt>) {
        let step_before = steps.map(|s| (event.step + 1).saturating_sub(s));
        let time_before = match (width, &self.max_lateness, &self.watermark) {
            (Some(width), Some(lateness), Some(watermark)) => Some(watermark - lateness - width),
            _ => None,
        };
        (step_before, time_before)
    }

    pub(super) fn append_access(&mut self, id: StateId, event: &Event) -> Result<Option<Row>> {
        let plan = self.plan.clone();
        let declaration = &plan.states[id.0 as usize];
        let layout = self.scan_layout(declaration);
        let mut value = event.value();
        if let Some(paths) = &declaration.event_fields {
            let mut paths = paths.clone();
            for p in ["tool", "status", "step", "tool_call_id"] {
                paths.push(vec![p.into()]);
            }
            for p in ["timestamp", "agent_id", "run_id"] {
                paths.push(vec!["metadata".into(), p.into()]);
            }
            value = project_fields(&value, &paths);
        }
        let row = Row::new(event.step, vec![value]);
        for filter in &declaration.append_filters {
            if !self
                .expr(declaration.policy_index, filter, &layout, &row)?
                .boolean()?
            {
                return Ok(None);
            }
        }
        let pi = declaration.policy_index;
        let (step_before, time_before, kind) = match declaration.retention {
            Retention::Window { steps, nanoseconds } => {
                let width = nanoseconds.map(BigInt::from);
                let (s, t) = self.expiry_bounds(event, steps, width.as_ref());
                // Index on time only when time can actually expire rows.
                let kind = if t.is_some() && steps.is_none() {
                    KeyKind::Time
                } else {
                    KeyKind::Step
                };
                (s, t, Some(kind))
            }
            _ => (None, None, None),
        };
        match &declaration.layout {
            StateLayout::Rows | StateLayout::OrderedRows { .. } => {
                if declaration.retention != Retention::TransientInput {
                    let bucket = &mut self.stores[id.0 as usize].rows;
                    bucket.push(event.step, event.timestamp.clone(), row.clone());
                    self.metrics.rows_evicted += bucket.evict(step_before, time_before.as_ref());
                }
            }
            StateLayout::HashRows { keys } => {
                let key = field_keys(&row, keys)?;
                let store = &mut self.stores[id.0 as usize].hash;
                let kind = kind.unwrap_or(KeyKind::Step);
                store.push(key, kind, event.step, event.timestamp.clone(), row.clone());
                if step_before.is_some() || time_before.is_some() {
                    let (evicted, visited) = store.sweep(kind, step_before, time_before.as_ref());
                    self.metrics.rows_evicted += evicted;
                    self.metrics.buckets_visited += visited;
                }
            }
            StateLayout::LatestRows { partition } => {
                let key = field_keys(&row, partition)?;
                self.stores[id.0 as usize].latest.insert(key, row.clone());
            }
            StateLayout::Aggregates {
                partition,
                groups,
                accumulators,
            } => {
                let partition = field_keys(&row, partition)?;
                let key = groups
                    .iter()
                    .map(|g| self.expr(pi, &g.expression, &layout, &row))
                    .collect::<Result<Vec<_>>>()?;
                let mut args = Vec::new();
                for a in accumulators {
                    args.push(if let Some(e) = &a.argument {
                        self.expr(pi, e, &layout, &row)?
                    } else {
                        Value::Null
                    });
                }
                let kinds = accumulators.iter().map(|a| a.function).collect::<Vec<_>>();
                let accumulator = self.stores[id.0 as usize]
                    .groups
                    .entry(partition)
                    .or_default()
                    .entry(key)
                    .or_default();
                accumulator.update(&kinds, &args, &1.into())?;
                // This prefix summary only grows. Unlike derived retractions,
                // its extrema need just their current value.
                for (i, k) in kinds.iter().enumerate() {
                    let best = match k {
                        AggregateIr::Min => accumulator.extrema[i].first_key_value(),
                        AggregateIr::Max => accumulator.extrema[i].last_key_value(),
                        _ => None,
                    }
                    .map(|(v, _)| v.clone());
                    if let Some(v) = best {
                        accumulator.extrema[i].clear();
                        accumulator.extrema[i].insert(v, 1.into());
                    }
                }
            }
            StateLayout::WindowedAggregates {
                partition,
                groups,
                accumulators,
                scope,
            } => {
                let partition = field_keys(&row, partition)?;
                let group = groups
                    .iter()
                    .map(|g| self.expr(pi, &g.expression, &layout, &row))
                    .collect::<Result<Vec<_>>>()?;
                let mut args = Vec::new();
                for a in accumulators {
                    args.push(if let Some(e) = &a.argument {
                        self.expr(pi, e, &layout, &row)?
                    } else {
                        Value::Null
                    });
                }
                let kinds = accumulators.iter().map(|a| a.function).collect::<Vec<_>>();
                let (key, before) = match scope {
                    LogicalTemporalScope::WithinSteps { steps } => (
                        BigInt::from(event.step),
                        Some(BigInt::from((event.step + 1).saturating_sub(*steps))),
                    ),
                    LogicalTemporalScope::WithinDuration { nanoseconds } => {
                        let width = nanoseconds.parse::<BigInt>().ok();
                        let (_, t) = self.expiry_bounds(event, None, width.as_ref());
                        (event.timestamp.clone(), t)
                    }
                    LogicalTemporalScope::Before { .. } => (BigInt::from(event.step), None),
                };
                let (expired, visited) = self.stores[id.0 as usize].windows.insert(
                    &kinds,
                    partition,
                    group,
                    key,
                    args,
                    before.as_ref(),
                )?;
                self.metrics.rows_evicted += expired;
                self.metrics.buckets_visited += visited;
            }
        }
        self.metrics.updates += 1;
        Ok(Some(row))
    }

    fn probes(
        &mut self,
        pi: usize,
        expressions: &[LogicalExpr],
        layout: &RowLayout,
        row: &Row,
    ) -> Result<Vec<Value>> {
        expressions
            .iter()
            .map(|e| self.expr(pi, e, layout, row))
            .collect()
    }

    /// Resolve scopes against the decision context. Faults surface only when
    /// at least one row would have been checked, matching per-row semantics.
    fn resolve(
        &mut self,
        pi: usize,
        scopes: &[LogicalTemporalScope],
        any_rows: bool,
    ) -> Result<Vec<Resolved>> {
        let mut out = Vec::with_capacity(scopes.len());
        for scope in scopes {
            out.push(match scope {
                LogicalTemporalScope::Before { anchor } => {
                    let anchor = self.expr(pi, anchor, &RowLayout::default(), &Row::new(0, vec![]));
                    let anchor = match anchor {
                        Ok(v) => v,
                        Err(_) if !any_rows => Value::Missing,
                        Err(e) => return Err(e),
                    };
                    if any_rows {
                        // Same fault as the reference comparison would raise.
                        binary(BinaryOpIr::Lt, Value::number(0), anchor.clone())?;
                    }
                    Resolved::Before(anchor)
                }
                LogicalTemporalScope::WithinSteps { steps } => {
                    Resolved::WithinSteps(*steps as i128)
                }
                LogicalTemporalScope::WithinDuration { nanoseconds } => {
                    match nanoseconds.parse::<BigInt>() {
                        Ok(width) => Resolved::WithinDuration(width),
                        Err(_) if !any_rows => Resolved::WithinDuration(BigInt::zero()),
                        Err(_) => return Err(error("invalid time")),
                    }
                }
            });
        }
        Ok(out)
    }

    /// The index range of `live` that can satisfy every scope. Steps are
    /// ordered; for time the monotone running maximum `time_hi` gives a
    /// sound lower bound (rows before it have `time <= time_hi < start`), and
    /// `in_scope` checks each remaining row exactly.
    fn window(&self, live: &[Stored], scopes: &[Resolved]) -> (usize, usize) {
        let step = self.context.step as i128;
        let (mut lo, mut hi) = (0, live.len());
        for scope in scopes {
            match scope {
                Resolved::Before(anchor) => {
                    if let Value::Number(n) = anchor {
                        hi = hi.min(live.partition_point(|s| Exact::integer(s.step) < *n));
                    }
                }
                Resolved::WithinSteps(steps) => {
                    lo = lo.max(live.partition_point(|s| (s.step as i128) < step - steps));
                    hi = hi.min(live.partition_point(|s| (s.step as i128) < step));
                }
                Resolved::WithinDuration(width) => {
                    let start = &self.context.time - width;
                    lo = lo.max(live.partition_point(|s| s.time_hi < start));
                    hi = hi.min(live.partition_point(|s| (s.step as i128) < step));
                }
            }
        }
        (lo, hi.max(lo))
    }

    /// Exact per-row check, equivalent to the reference temporal predicates.
    fn in_scope(&self, item: &Stored, scopes: &[Resolved]) -> bool {
        let step = item.step as i128;
        let now = self.context.step as i128;
        scopes.iter().all(|scope| match scope {
            Resolved::Before(anchor) => match anchor {
                Value::Number(n) => Exact::integer(item.step) < *n,
                _ => false,
            },
            Resolved::WithinSteps(steps) => step >= now - steps && step < now,
            Resolved::WithinDuration(width) => {
                step < now
                    && item.time >= &self.context.time - width
                    && item.time <= self.context.time
            }
        })
    }

    /// Rows of `bucket` inside every scope, in step order.
    fn scoped<'a>(
        &mut self,
        pi: usize,
        bucket: &'a Bucket,
        scopes: &[LogicalTemporalScope],
    ) -> Result<Vec<&'a Row>> {
        let live = bucket.live();
        let resolved = self.resolve(pi, scopes, !live.is_empty())?;
        let (lo, hi) = self.window(live, &resolved);
        self.metrics.rows_read += hi - lo;
        Ok(live[lo..hi]
            .iter()
            .filter(|item| self.in_scope(item, &resolved))
            .map(|item| &item.row)
            .collect())
    }

    pub(super) fn read_access(
        &mut self,
        pi: usize,
        logical: PlanNodeId,
        implementation: &Algorithm,
        inputs: &[OpId],
    ) -> Result<Rows> {
        let id = implementation.state().unwrap();
        let plan = self.plan.clone();
        let declaration = &plan.states[id.0 as usize];
        let logical_op = &plan.source.bundle.policies[pi].nodes[logical.0 as usize].operator;
        let mapping = plan.incremental.policies[pi]
            .nodes
            .iter()
            .find(|n| n.logical == logical)
            .unwrap();
        let empty = Row::new(0, vec![]);
        match implementation {
            Algorithm::StreamScan { .. } => {
                if declaration.retention == Retention::TransientInput {
                    return Err(error("attempted read of transient source"));
                }
                let live = self.stores[id.0 as usize].rows.live();
                self.metrics.rows_read += live.len();
                Ok(bag(live.iter().map(|s| s.row.clone())))
            }
            Algorithm::HashLookup { probes, scopes, .. } => {
                let key = self.probes(pi, probes, &RowLayout::default(), &empty)?;
                let LogicalOperator::Filter { predicate, .. } = logical_op else {
                    unreachable!()
                };
                // The store is taken out so predicate evaluation may borrow self.
                let store = std::mem::take(&mut self.stores[id.0 as usize]);
                self.metrics.buckets_visited += 1;
                let result = (|| {
                    let mut out = Rows::default();
                    if let Some(bucket) = store.hash.get(&key) {
                        for r in self.scoped(pi, bucket, scopes)? {
                            if self.expr(pi, predicate, &mapping.layout, r)?.boolean()? {
                                out.insert_weight(r.clone(), BigInt::from(1));
                            }
                        }
                    }
                    Ok(out)
                })();
                self.stores[id.0 as usize] = store;
                result
            }
            Algorithm::TemporalRange { scope, .. } => {
                let store = std::mem::take(&mut self.stores[id.0 as usize]);
                let result = self
                    .scoped(pi, &store.rows, std::slice::from_ref(scope))
                    .map(|rows| bag(rows.into_iter().cloned()));
                self.stores[id.0 as usize] = store;
                result
            }
            Algorithm::LatestLookup { probes, .. } => {
                let key = self.probes(pi, probes, &RowLayout::default(), &empty)?;
                let row = self.stores[id.0 as usize].latest.get(&key).cloned();
                self.metrics.rows_read += usize::from(row.is_some());
                Ok(bag(row))
            }
            Algorithm::MaintainedAggregate { probes, .. } => {
                let key = self.probes(pi, probes, &RowLayout::default(), &empty)?;
                let (groups, accumulators, scope) = match &declaration.layout {
                    StateLayout::Aggregates {
                        groups,
                        accumulators,
                        ..
                    } => (groups, accumulators, None),
                    StateLayout::WindowedAggregates {
                        groups,
                        accumulators,
                        scope,
                        ..
                    } => (groups, accumulators, Some(scope)),
                    _ => unreachable!(),
                };
                let kinds = accumulators.iter().map(|a| a.function).collect::<Vec<_>>();
                let store = &self.stores[id.0 as usize];
                let mut visited = 0;
                let rows: Vec<Row> = match scope {
                    None => store
                        .groups
                        .get(&key)
                        .into_iter()
                        .flat_map(|g| g.iter().map(|(k, a)| a.row(k.clone(), &kinds)))
                        .collect(),
                    Some(scope) => {
                        // Decision bounds: in scope iff key >= now - window (and,
                        // for time, key <= now; steps are always < now).
                        let (before, until) = match scope {
                            LogicalTemporalScope::WithinSteps { steps } => {
                                (BigInt::from(self.context.step) - BigInt::from(*steps), None)
                            }
                            LogicalTemporalScope::WithinDuration { nanoseconds } => {
                                let width = nanoseconds.parse::<BigInt>().unwrap_or_default();
                                (&self.context.time - width, Some(self.context.time.clone()))
                            }
                            LogicalTemporalScope::Before { .. } => (BigInt::zero(), None),
                        };
                        let mut rows = Vec::new();
                        if let Some(partition) = store.windows.get(&key) {
                            for (group, acc) in partition.live(&before) {
                                visited += 1;
                                if let Some(view) = acc.view(&kinds, &before, until.as_ref())? {
                                    rows.push(view.row(group.clone(), &kinds));
                                }
                            }
                        }
                        rows
                    }
                };
                self.metrics.groups_visited += visited;
                if groups.is_empty() && rows.is_empty() {
                    return Ok(bag([Accumulator::default().row(vec![], &kinds)]));
                }
                Ok(bag(rows))
            }
            Algorithm::IndexedJoin {
                probes,
                right_scopes,
                ..
            } => {
                let left = self.rows(pi, inputs[0])?;
                let LogicalOperator::Join { predicate, .. } = logical_op else {
                    unreachable!()
                };
                let inc_node =
                    &plan.incremental.policies[pi].program.source.nodes[mapping.incremental.0];
                let a::Operator::Join {
                    predicate: function,
                    ..
                } = inc_node
                else {
                    unreachable!()
                };
                let join_layout = &plan.incremental.policies[pi].functions[&function.name].layout;
                let store = std::mem::take(&mut self.stores[id.0 as usize]);
                let result = (|| {
                    let mut out = Rows::default();
                    for (l, lw) in left.iter() {
                        let mut padded = l.clone();
                        padded.values.push(Value::Missing);
                        let key = self.probes(pi, probes, join_layout, &padded)?;
                        self.metrics.buckets_visited += 1;
                        let Some(bucket) = store.hash.get(&key) else {
                            continue;
                        };
                        for r in self.scoped(pi, bucket, right_scopes)? {
                            let combined = pair(l, r);
                            if self
                                .expr(pi, predicate, join_layout, &combined)?
                                .boolean()?
                            {
                                out.insert_weight(combined, lw.clone());
                            }
                        }
                    }
                    Ok(out)
                })();
                self.stores[id.0 as usize] = store;
                result
            }
            _ => Err(error("not a physical access instruction")),
        }
    }
}

fn field_keys(row: &Row, keys: &[TypedField]) -> Result<Vec<Value>> {
    keys.iter()
        .map(|k| row.values[0].clone().path(&k.path))
        .collect()
}
