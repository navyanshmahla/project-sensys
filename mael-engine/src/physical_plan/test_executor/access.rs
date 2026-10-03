use super::*;
use crate::incremental_plan::test_support::project_fields;
use crate::optimizer::reference::value::binary;
use crate::policy_ir::BinaryOpIr;
use std::ops::Bound::{Excluded, Included};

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

    pub(super) fn append_access(&mut self, id: StateId, event: &Event) -> Result<Option<Row>> {
        let declaration = self.plan.states[id.0 as usize].clone();
        let layout = self.scan_layout(&declaration);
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
        match &declaration.layout {
            StateLayout::Rows => {
                if declaration.retention != Retention::TransientInput {
                    self.stores[id.0 as usize].rows =
                        self.stores[id.0 as usize].rows.add(&bag([row.clone()]));
                }
            }
            StateLayout::HashRows { keys } => {
                let key = field_keys(&row, keys)?;
                let bucket = self.stores[id.0 as usize].hash.entry(key).or_default();
                *bucket = bucket.add(&bag([row.clone()]));
            }
            StateLayout::OrderedRows { key } => {
                let value = row.values[0].clone().path(&key.path)?;
                let bucket = self.stores[id.0 as usize].ordered.entry(value).or_default();
                *bucket = bucket.add(&bag([row.clone()]));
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
                // This access path only receives admitted base appends. Unlike
                // derived retractions, its extrema need just their current value.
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

    fn scoped(
        &mut self,
        pi: usize,
        row: &Row,
        layout: &RowLayout,
        scopes: &[LogicalTemporalScope],
    ) -> Result<bool> {
        for scope in scopes {
            let step = row.values[0].clone().path(&["step".into()])?;
            let end = Value::number(self.context.step);
            let pass = match scope {
                LogicalTemporalScope::Before { anchor } => {
                    binary(BinaryOpIr::Lt, step, self.expr(pi, anchor, layout, row)?)?.boolean()?
                }
                LogicalTemporalScope::WithinSteps { steps } => {
                    binary(
                        BinaryOpIr::Gte,
                        step.clone(),
                        Value::number(BigInt::from(self.context.step) - BigInt::from(*steps)),
                    )?
                    .boolean()?
                        && binary(BinaryOpIr::Lt, step, end)?.boolean()?
                }
                LogicalTemporalScope::WithinDuration { nanoseconds } => {
                    let width = nanoseconds
                        .parse::<BigInt>()
                        .map_err(|_| error("invalid time"))?;
                    let ts = row.values[0]
                        .clone()
                        .path(&["metadata".into(), "timestamp".into()])?;
                    binary(BinaryOpIr::Lt, step, end)?.boolean()?
                        && binary(
                            BinaryOpIr::Gte,
                            ts.clone(),
                            Value::Timestamp(&self.context.time - width),
                        )?
                        .boolean()?
                        && binary(
                            BinaryOpIr::Lte,
                            ts,
                            Value::Timestamp(self.context.time.clone()),
                        )?
                        .boolean()?
                }
            };
            if !pass {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn read_access(
        &mut self,
        pi: usize,
        logical: PlanNodeId,
        implementation: &Algorithm,
        inputs: &[OpId],
    ) -> Result<Rows> {
        let id = implementation.state().unwrap();
        let declaration = self.plan.states[id.0 as usize].clone();
        let source_layout = self.scan_layout(&declaration);
        let logical_op = self.plan.source.bundle.policies[pi].nodes[logical.0 as usize]
            .operator
            .clone();
        let mapping = self.plan.incremental.policies[pi]
            .nodes
            .iter()
            .find(|n| n.logical == logical)
            .unwrap()
            .clone();
        let empty = Row::new(0, vec![]);
        match implementation {
            Algorithm::StreamScan { .. } => {
                if declaration.retention == Retention::TransientInput {
                    return Err(error("attempted read of transient source"));
                }
                let rows = self.stores[id.0 as usize].rows.clone();
                self.metrics.rows_read += rows.iter().count();
                Ok(rows)
            }
            Algorithm::HashLookup { probes, scopes, .. } => {
                let key = self.probes(pi, probes, &RowLayout::default(), &empty)?;
                let rows = self.stores[id.0 as usize]
                    .hash
                    .get(&key)
                    .cloned()
                    .unwrap_or_default();
                self.metrics.rows_read += rows.iter().count();
                let LogicalOperator::Filter { predicate, .. } = logical_op else {
                    unreachable!()
                };
                let mut out = Vec::new();
                for r in expand(&rows)? {
                    if self.scoped(pi, &r, &source_layout, scopes)?
                        && self.expr(pi, &predicate, &mapping.layout, &r)?.boolean()?
                    {
                        out.push(r);
                    }
                }
                Ok(bag(out))
            }
            Algorithm::TemporalRange { scope, .. } => {
                let (lower, upper) = match scope {
                    LogicalTemporalScope::Before { .. } => (
                        std::ops::Bound::Unbounded,
                        Excluded(Value::number(self.context.step)),
                    ),
                    LogicalTemporalScope::WithinSteps { steps } => (
                        Included(Value::number(
                            BigInt::from(self.context.step) - BigInt::from(*steps),
                        )),
                        Excluded(Value::number(self.context.step)),
                    ),
                    LogicalTemporalScope::WithinDuration { nanoseconds } => (
                        Included(Value::Timestamp(
                            &self.context.time - nanoseconds.parse::<BigInt>().unwrap(),
                        )),
                        Included(Value::Timestamp(self.context.time.clone())),
                    ),
                };
                let rows = self.stores[id.0 as usize]
                    .ordered
                    .range((lower, upper))
                    .fold(Rows::default(), |a, (_, b)| a.add(b));
                self.metrics.rows_read += rows.iter().count();
                let mut out = Vec::new();
                for r in expand(&rows)? {
                    if self.scoped(pi, &r, &source_layout, std::slice::from_ref(scope))? {
                        out.push(r);
                    }
                }
                Ok(bag(out))
            }
            Algorithm::LatestLookup { probes, .. } => {
                let key = self.probes(pi, probes, &RowLayout::default(), &empty)?;
                let row = self.stores[id.0 as usize].latest.get(&key).cloned();
                self.metrics.rows_read += usize::from(row.is_some());
                Ok(bag(row))
            }
            Algorithm::MaintainedAggregate { probes, .. } => {
                let key = self.probes(pi, probes, &RowLayout::default(), &empty)?;
                let StateLayout::Aggregates {
                    groups,
                    accumulators,
                    ..
                } = &declaration.layout
                else {
                    unreachable!()
                };
                let kinds = accumulators.iter().map(|a| a.function).collect::<Vec<_>>();
                let groups_state = self.stores[id.0 as usize].groups.get(&key);
                if groups.is_empty() && groups_state.is_none_or(BTreeMap::is_empty) {
                    return Ok(bag([Accumulator::default().row(vec![], &kinds)]));
                }
                Ok(bag(groups_state.into_iter().flat_map(|g| {
                    g.iter().map(|(k, a)| a.row(k.clone(), &kinds))
                })))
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
                    &self.plan.incremental.policies[pi].program.source.nodes[mapping.incremental.0];
                let a::Operator::Join {
                    predicate: function,
                    ..
                } = inc_node
                else {
                    unreachable!()
                };
                let join_layout = self.plan.incremental.policies[pi].functions[&function.name]
                    .layout
                    .clone();
                let mut out = Vec::new();
                for (l, lw) in left.iter() {
                    let mut padded = l.clone();
                    padded.values.push(Value::Missing);
                    let key = self.probes(pi, probes, &join_layout, &padded)?;
                    let right = self.stores[id.0 as usize]
                        .hash
                        .get(&key)
                        .cloned()
                        .unwrap_or_default();
                    self.metrics.rows_read += right.iter().count();
                    for (r, rw) in right.iter() {
                        let combined = pair(l, r);
                        if self.scoped(pi, r, &source_layout, right_scopes)?
                            && self
                                .expr(pi, &predicate, &join_layout, &combined)?
                                .boolean()?
                        {
                            out.push((combined, lw * rw));
                        }
                    }
                }
                Ok(Rows::from_changes(out))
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
