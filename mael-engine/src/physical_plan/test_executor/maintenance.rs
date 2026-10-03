use super::*;

impl Executor {
    pub(super) fn update_node(
        &mut self,
        pi: usize,
        node: &FlowNode,
        inputs: &[&Rows],
    ) -> Result<Rows> {
        let plan = self.plan.clone();
        let op = &plan.incremental.policies[pi].program.source.nodes[node.incremental.0];
        self.metrics.updates += inputs.iter().map(|r| r.len()).sum::<usize>();
        let delta = match &node.algorithm {
            FlowAlgorithm::DeltaFilter | FlowAlgorithm::DeltaProject => {
                self.recompute(pi, op, inputs)?
            }
            FlowAlgorithm::DeltaJoin { keys } => {
                let a::Operator::Join { predicate, .. } = op else {
                    unreachable!()
                };
                let left_keys = keys.iter().map(|(l, _)| l.clone()).collect::<Vec<_>>();
                let right_keys = keys.iter().map(|(_, r)| r.clone()).collect::<Vec<_>>();
                let dl = buckets(inputs[0], &left_keys)?;
                let dr = buckets(inputs[1], &right_keys)?;
                // The three terms read the old indexes by reference; the state is
                // taken out of `self` so predicate evaluation may borrow `self`.
                let mut state = std::mem::take(&mut self.maintained[pi][node.id.0]);
                let mut changes = Rows::default();
                let joined = self
                    .join_buckets(pi, predicate, &dl, &state.right, &mut changes)
                    .and_then(|()| self.join_buckets(pi, predicate, &state.left, &dr, &mut changes))
                    .and_then(|()| self.join_buckets(pi, predicate, &dl, &dr, &mut changes))
                    .and_then(|()| apply_buckets(&mut state.left, dl))
                    .and_then(|()| apply_buckets(&mut state.right, dr));
                self.maintained[pi][node.id.0] = state;
                joined?;
                changes
            }
            FlowAlgorithm::KeyedAggregate => {
                let a::Operator::Aggregate {
                    keys, reductions, ..
                } = op
                else {
                    unreachable!()
                };
                let kinds = reductions.iter().map(|r| r.function).collect::<Vec<_>>();
                let global = keys.output == a::FunctionOutput::Tuple(0);
                let mut evaluated = Vec::new();
                let mut touched = BTreeSet::new();
                if global {
                    touched.insert(vec![]);
                }
                for (row, w) in inputs[0].iter() {
                    let key = self.call(pi, keys, row)?;
                    for v in &key {
                        v.required()?;
                    }
                    let mut args = Vec::new();
                    for r in reductions {
                        args.push(if let Some(f) = &r.argument {
                            self.call(pi, f, row)?[0].clone()
                        } else {
                            Value::Null
                        });
                    }
                    touched.insert(key.clone());
                    evaluated.push((key, args, w.clone()));
                }
                let state = &mut self.maintained[pi][node.id.0];
                let old = bag(touched
                    .iter()
                    .filter_map(|key| state.groups.get(key).map(|a| a.row(key.clone(), &kinds))));
                if global {
                    state.groups.entry(vec![]).or_default();
                }
                for (key, args, w) in evaluated {
                    state
                        .groups
                        .entry(key)
                        .or_default()
                        .update(&kinds, &args, &w)?;
                }
                if !global {
                    state.groups.retain(|_, a| !a.count.is_zero());
                }
                let mut delta = bag(touched
                    .into_iter()
                    .filter_map(|key| state.groups.get(&key).map(|a| a.row(key.clone(), &kinds))));
                delta.add_assign(&old.negate());
                delta
            }
            FlowAlgorithm::CountedDistinct => {
                let state = &mut self.maintained[pi][node.id.0];
                let mut changes = BTreeMap::<Vec<Value>, Rows>::new();
                for (r, w) in inputs[0].iter() {
                    changes
                        .entry(r.values.clone())
                        .or_default()
                        .insert_weight(r.clone(), w.clone());
                }
                let mut delta = Rows::default();
                for (key, change) in changes {
                    let bucket = state.representatives.entry(key.clone()).or_default();
                    let before = bucket.iter().next().map(|(r, _)| r.clone());
                    bucket.apply_in_place(&change).map_err(error)?;
                    let after = bucket.iter().next().map(|(r, _)| r.clone());
                    if bucket.is_empty() {
                        state.representatives.remove(&key);
                    }
                    if before != after {
                        if let Some(r) = before {
                            delta.insert_weight(r, BigInt::from(-1));
                        }
                        if let Some(r) = after {
                            delta.insert_weight(r, BigInt::from(1));
                        }
                    }
                }
                delta
            }
            FlowAlgorithm::OrderedSelection => {
                let mut changes = Rows::default();
                for (r, w) in inputs[0].iter() {
                    let row = match op {
                        a::Operator::Sort {
                            keys, descending, ..
                        }
                        | a::Operator::TopK {
                            keys, descending, ..
                        } => self.decorate(pi, keys, descending, r)?,
                        _ => r.clone(),
                    };
                    changes.insert_weight(row, w.clone());
                }
                let state = &mut self.maintained[pi][node.id.0];
                let count = match op {
                    a::Operator::TopK { count, .. } | a::Operator::Limit { count, .. } => {
                        Some(*count)
                    }
                    _ => None,
                };
                let previous = match count {
                    Some(count) => prefix(&state.ordered, count),
                    None => state.ordered.clone(),
                };
                state.ordered.apply_in_place(&changes).map_err(error)?;
                let mut delta = match count {
                    Some(count) => prefix(&state.ordered, count),
                    None => state.ordered.clone(),
                };
                delta.add_assign(&previous.negate());
                delta
            }
            _ => return Err(error("unexpected append instruction")),
        };
        let state = &mut self.maintained[pi][node.id.0];
        if node.retain_output {
            state.output.apply_in_place(&delta).map_err(error)?;
        }
        Ok(delta)
    }

    fn join_buckets(
        &mut self,
        pi: usize,
        f: &a::Function,
        left: &HashMap<Vec<Value>, Rows>,
        right: &HashMap<Vec<Value>, Rows>,
        out: &mut Rows,
    ) -> Result<()> {
        for (key, rows) in left {
            if let Some(matches) = right.get(key) {
                self.join_into(pi, f, rows, matches, out)?;
            }
        }
        Ok(())
    }
}

fn buckets(rows: &Rows, keys: &[ColumnKey]) -> Result<HashMap<Vec<Value>, Rows>> {
    let mut result = HashMap::<Vec<Value>, Rows>::new();
    for (r, w) in rows.iter() {
        let key = keys
            .iter()
            .map(|k| r.values[k.column].clone().path(&k.path))
            .collect::<Result<Vec<_>>>()?;
        result
            .entry(key)
            .or_default()
            .insert_weight(r.clone(), w.clone());
    }
    Ok(result)
}
fn apply_buckets(
    state: &mut HashMap<Vec<Value>, Rows>,
    delta: HashMap<Vec<Value>, Rows>,
) -> Result<()> {
    for (key, changes) in delta {
        let rows = state.entry(key.clone()).or_default();
        rows.apply_in_place(&changes).map_err(error)?;
        if rows.is_empty() {
            state.remove(&key);
        }
    }
    Ok(())
}
