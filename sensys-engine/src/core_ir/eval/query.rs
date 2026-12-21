//! Query operators.

use super::{matches_all, present, Data, Executor, Frame};
use crate::core_ir::error;
use crate::core_ir::ir::{Cardinality, NodeId, Op, SortKey, SortKeyKind, Window};
use crate::core_ir::value::{binary, integer};
use crate::core_ir::value::{EvalResult, Value};
use crate::core_ir::ir::{BinaryOpIr, OrderDirectionIr};
use num_bigint::BigInt;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

impl Executor<'_> {
    pub(super) fn node(&mut self, id: NodeId) -> EvalResult<Data> {
        if !self.active_nodes.insert(id) {
            return Err(error("cyclic plan"));
        }
        let result = match self.nodes.get(&id).copied() {
            Some(op) => self.op(id, op),
            None => Err(error("unknown plan node")),
        };
        self.active_nodes.remove(&id);
        result
    }

    /// Whether any row survives, without evaluating sort keys or projections.
    pub(super) fn nonempty(&mut self, name: &str, id: NodeId) -> EvalResult<bool> {
        if !self.active_nodes.insert(id) {
            return Err(error("cyclic plan"));
        }
        let result = self.nonempty_inner(name, id);
        self.active_nodes.remove(&id);
        result
    }

    fn nonempty_inner(&mut self, name: &str, id: NodeId) -> EvalResult<bool> {
        let op = self
            .nodes
            .get(&id)
            .copied()
            .ok_or_else(|| error("unknown plan node"))?;
        match op {
            Op::Materialize {
                mode: Cardinality::Scalar,
                ..
            } => {
                let value = self.op(id, op).and_then(Data::value);
                self.lets.insert(name.into(), value.clone());
                value.map(|v| present(&v))
            }
            Op::Materialize { input, .. }
            | Op::Project { input, .. }
            | Op::Sort { input, .. }
            | Op::Distinct { input } => self.nonempty(name, *input),
            Op::Limit { input, count } | Op::TopK { input, count, .. } => {
                Ok(*count > 0 && self.nonempty(name, *input)?)
            }
            op => {
                let rows = self.op(id, op)?.rows()?;
                self.note_found(&rows);
                Ok(!rows.is_empty())
            }
        }
    }

    fn op(&mut self, id: NodeId, op: &Op) -> EvalResult<Data> {
        let rows = match op {
            Op::Scan {
                kind,
                alias,
                matching,
                window,
            } => {
                let input = self.input;
                let candidates = match self.rows {
                    Some((rule, source)) => source.scan(rule, id),
                    None => input.history.iter().collect(),
                };
                let mut rows = Vec::new();
                for event in candidates {
                    if event.kind != *kind || !matches_all(&event.value, matching) {
                        continue;
                    }
                    if let Some(window) = window {
                        if !self.in_window(window, event.step, &event.time)? {
                            continue;
                        }
                    }
                    rows.push(Frame {
                        aliases: BTreeMap::from([(alias.clone(), event.value.clone())]),
                        events: BTreeMap::from([(alias.clone(), (event.step, event.id.clone()))]),
                        kinds: BTreeMap::from([(alias.clone(), event.kind.clone())]),
                        ..Frame::default()
                    });
                }
                rows
            }
            Op::LetRef { name, alias } => self
                .let_value(name)?
                .array()?
                .into_iter()
                .enumerate()
                .map(|(position, value)| Frame {
                    aliases: BTreeMap::from([(alias.clone(), value)]),
                    positions: BTreeMap::from([(alias.clone(), position)]),
                    ..Frame::default()
                })
                .collect(),
            Op::Filter { input, predicate } => {
                let mut kept = Vec::new();
                for frame in self.node(*input)?.rows()? {
                    let keep = self.eval(predicate, &frame).and_then(|value| value.boolean());
                    if keep.is_err() {
                        // The row a value was missing on, for the reason.
                        self.at = frame.found().collect();
                    }
                    if keep? {
                        kept.push(frame);
                    }
                }
                kept
            }
            Op::Join {
                left,
                right,
                predicate,
            } => {
                let left = self.node(*left)?.rows()?;
                let right = self.node(*right)?.rows()?;
                let mut product = Vec::new();
                for l in left {
                    for r in &right {
                        let mut frame = l.clone();
                        frame.aliases.extend(r.aliases.clone());
                        frame.events.extend(r.events.clone());
                        frame.kinds.extend(r.kinds.clone());
                        frame.positions.extend(r.positions.clone());
                        frame.groups.extend(r.groups.clone());
                        frame.aggregates.extend(r.aggregates.clone());
                        if self.eval(predicate, &frame)?.boolean()? {
                            product.push(frame);
                        }
                    }
                }
                product
            }
            Op::Aggregate {
                input,
                keys,
                aggregates,
            } => {
                let known = match self.rows {
                    Some((rule, source)) if keys.is_empty() => source.aggregate(rule, id),
                    _ => None,
                };
                if let Some(aggregates) = known {
                    return Ok(Data::Rows(vec![Frame { aggregates, ..Frame::default() }]));
                }
                let mut partitions: BTreeMap<Vec<Value>, Vec<Frame>> = BTreeMap::new();
                if keys.is_empty() {
                    partitions.insert(Vec::new(), Vec::new());
                }
                for frame in self.node(*input)?.rows()? {
                    let mut key = Vec::with_capacity(keys.len());
                    for group in keys {
                        let value = self.eval(&group.expr, &frame)?;
                        value.required()?;
                        key.push(value);
                    }
                    partitions.entry(key).or_default().push(frame);
                }
                let mut result = Vec::new();
                for (key, members) in partitions {
                    let mut frame = Frame::default();
                    for (group, value) in keys.iter().zip(key) {
                        frame.groups.insert(group.slot, value);
                    }
                    for call in aggregates {
                        let values = match &call.argument {
                            Some(argument) => {
                                let mut values = Vec::with_capacity(members.len());
                                for member in &members {
                                    values.push(self.eval(argument, member)?);
                                }
                                Some(values)
                            }
                            None => None,
                        };
                        let registry = self.registry;
                        let function = registry
                            .aggregate(&call.function)
                            .ok_or_else(|| error("unknown aggregate"))?;
                        frame
                            .aggregates
                            .insert(call.slot, function.eval(values, members.len())?);
                    }
                    result.push(frame);
                }
                result
            }
            Op::Sort { input, keys } => {
                let rows = self.node(*input)?.rows()?;
                self.sorted(rows, keys)?
            }
            Op::TopK { input, keys, count } => {
                // A stable sort keeps ties in input order, as a bounded top-k does.
                let rows = self.node(*input)?.rows()?;
                let mut rows = self.sorted(rows, keys)?;
                rows.truncate(usize::try_from(*count).unwrap_or(usize::MAX));
                rows
            }
            Op::Limit { input, count } => {
                let mut rows = self.node(*input)?.rows()?;
                rows.truncate(usize::try_from(*count).unwrap_or(usize::MAX));
                rows
            }
            Op::Project { input, expr } => {
                let mut rows = self.node(*input)?.rows()?;
                for frame in &mut rows {
                    frame.projected = Some(self.eval(expr, frame)?);
                }
                rows
            }
            Op::Distinct { input } => {
                let mut seen = BTreeSet::new();
                let mut rows = Vec::new();
                for frame in self.node(*input)?.rows()? {
                    let value = frame
                        .projected
                        .as_ref()
                        .ok_or_else(|| error("DISTINCT before projection"))?;
                    if seen.insert(value.clone()) {
                        rows.push(frame);
                    }
                }
                rows
            }
            Op::Materialize { input, mode } => {
                let rows = self.node(*input)?.rows()?;
                self.note_found(&rows);
                let values = rows
                    .into_iter()
                    .map(|frame| {
                        frame
                            .projected
                            .ok_or_else(|| error("materialization before projection"))
                    })
                    .collect::<EvalResult<Vec<_>>>()?;
                return Ok(Data::Value(match mode {
                    Cardinality::Array => Value::Array(values),
                    Cardinality::Scalar | Cardinality::OptionalSingle => {
                        if values.len() > 1 {
                            return Err(error("scalar cardinality exceeded"));
                        }
                        values.into_iter().next().unwrap_or(Value::Missing)
                    }
                }));
            }
        };
        Ok(Data::Rows(rows))
    }

    /// Whether an event at `step`/`time` is inside `window`, relative to the
    /// decided event.
    fn in_window(&mut self, window: &Window, step: u64, time: &BigInt) -> EvalResult<bool> {
        let current = &self.input.event;
        Ok(match window {
            Window::Before { anchor } => {
                let anchor = self.eval(anchor, &Frame::default())?;
                binary(BinaryOpIr::Lt, Value::number(step), anchor)?.boolean()?
            }
            Window::WithinSteps { steps } => step < current.step && current.step - step <= *steps,
            Window::WithinDuration { nanoseconds } => {
                let width = integer(nanoseconds)?;
                if width < BigInt::from(0) {
                    return Err(error("negative temporal window"));
                }
                step < current.step && *time <= current.time && *time >= &current.time - width
            }
        })
    }

    /// Stable sort: every key of every row is evaluated first; ties keep
    /// input order.
    fn sorted(&mut self, rows: Vec<Frame>, keys: &[SortKey]) -> EvalResult<Vec<Frame>> {
        let mut decorated = Vec::with_capacity(rows.len());
        for row in rows {
            let mut values = Vec::with_capacity(keys.len());
            for key in keys {
                let value = match &key.key {
                    SortKeyKind::Expr { expr } => self.eval(expr, &row)?,
                    SortKeyKind::EventStep { alias } => Value::number(
                        row.events
                            .get(alias)
                            .ok_or_else(|| error("unknown alias"))?
                            .0,
                    ),
                    SortKeyKind::EventId { alias } => Value::String(
                        row.events
                            .get(alias)
                            .ok_or_else(|| error("unknown alias"))?
                            .1
                            .clone(),
                    ),
                    SortKeyKind::Position { alias } => Value::number(
                        *row.positions
                            .get(alias)
                            .ok_or_else(|| error("unknown binding position"))?,
                    ),
                };
                value.required()?;
                values.push(value);
            }
            decorated.push((values, row));
        }
        decorated.sort_by(|(a, _), (b, _)| {
            for ((a, b), key) in a.iter().zip(b).zip(keys) {
                let order = match key.direction {
                    OrderDirectionIr::Asc => a.cmp(b),
                    OrderDirectionIr::Desc => b.cmp(a),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
            Ordering::Equal
        });
        Ok(decorated.into_iter().map(|(_, row)| row).collect())
    }
}
