use super::*;

impl Executor {
    pub(super) fn update_node(
        &mut self,
        pi: usize,
        node: &FlowNode,
        inputs: &[Rows],
    ) -> Result<Rows> {
        let op =
            self.plan.incremental.policies[pi].program.source.nodes[node.incremental.0].clone();
        self.metrics.updates += inputs.iter().map(|r| r.iter().count()).sum::<usize>();
        let delta = match &node.algorithm {
            FlowAlgorithm::DeltaFilter | FlowAlgorithm::DeltaProject => {
                self.recompute(pi, &op, inputs)?
            }
            FlowAlgorithm::DeltaJoin { keys } => {
                let a::Operator::Join { predicate, .. } = &op else {
                    unreachable!()
                };
                let left_keys = keys.iter().map(|(l, _)| l.clone()).collect::<Vec<_>>();
                let right_keys = keys.iter().map(|(_, r)| r.clone()).collect::<Vec<_>>();
                let dl = buckets(&inputs[0], &left_keys)?;
                let dr = buckets(&inputs[1], &right_keys)?;
                let old = self.maintained[pi][node.id.0].clone();
                let mut changes = self.join_buckets(pi, predicate, &dl, &old.right)?;
                changes = changes.add(&self.join_buckets(pi, predicate, &old.left, &dr)?);
                changes = changes.add(&self.join_buckets(pi, predicate, &dl, &dr)?);
                // Only after all three terms have read old snapshots do indexes advance.
                let state = &mut self.maintained[pi][node.id.0];
                apply_buckets(&mut state.left, dl)?;
                apply_buckets(&mut state.right, dr)?;
                changes
            }
            FlowAlgorithm::KeyedAggregate => {
                let a::Operator::Aggregate {
                    keys, reductions, ..
                } = &op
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
                let new = bag(touched
                    .into_iter()
                    .filter_map(|key| state.groups.get(&key).map(|a| a.row(key.clone(), &kinds))));
                new.difference(&old)
            }
            FlowAlgorithm::CountedDistinct => {
                let state = &mut self.maintained[pi][node.id.0];
                let changes = inputs[0].iter().fold(
                    BTreeMap::<Vec<Value>, Rows>::new(),
                    |mut out, (r, w)| {
                        let bucket = out.entry(r.values.clone()).or_default();
                        *bucket = bucket.add(&Rows::from_changes([(r.clone(), w.clone())]));
                        out
                    },
                );
                let mut old = Vec::new();
                let mut new = Vec::new();
                for (key, delta) in changes {
                    let bucket = state.representatives.entry(key.clone()).or_default();
                    if let Some((r, _)) = bucket.iter().next() {
                        old.push(r.clone());
                    }
                    *bucket = bucket.applied(&delta).map_err(error)?;
                    if let Some((r, _)) = bucket.iter().next() {
                        new.push(r.clone());
                    }
                    if bucket.iter().next().is_none() {
                        state.representatives.remove(&key);
                    }
                }
                bag(new).difference(&bag(old))
            }
            FlowAlgorithm::OrderedSelection => {
                let mut changes = Vec::new();
                for (r, w) in inputs[0].iter() {
                    let row = match &op {
                        a::Operator::Sort {
                            keys, descending, ..
                        }
                        | a::Operator::TopK {
                            keys, descending, ..
                        } => self.decorate(pi, keys, descending, r)?,
                        _ => r.clone(),
                    };
                    changes.push((row, w.clone()));
                }
                let state = &mut self.maintained[pi][node.id.0];
                let previous = match op {
                    a::Operator::TopK { count, .. } | a::Operator::Limit { count, .. } => {
                        prefix(&state.ordered, count)
                    }
                    _ => state.ordered.clone(),
                };
                state.ordered = state
                    .ordered
                    .applied(&Rows::from_changes(changes))
                    .map_err(error)?;
                let output = match op {
                    a::Operator::TopK { count, .. } | a::Operator::Limit { count, .. } => {
                        prefix(&state.ordered, count)
                    }
                    _ => state.ordered.clone(),
                };
                output.difference(&previous)
            }
            _ => return Err(error("unexpected append instruction")),
        };
        let state = &mut self.maintained[pi][node.id.0];
        if node.retain_output {
            state.output = state.output.applied(&delta).map_err(error)?;
        }
        Ok(delta)
    }

    fn join_buckets(
        &mut self,
        pi: usize,
        f: &a::Function,
        left: &HashMap<Vec<Value>, Rows>,
        right: &HashMap<Vec<Value>, Rows>,
    ) -> Result<Rows> {
        let mut out = Rows::default();
        for (key, rows) in left {
            if let Some(matches) = right.get(key) {
                out = out.add(&self.join_product(pi, f, rows, matches)?);
            }
        }
        Ok(out)
    }
}

fn buckets(rows: &Rows, keys: &[ColumnKey]) -> Result<HashMap<Vec<Value>, Rows>> {
    let mut result = HashMap::<Vec<Value>, Rows>::new();
    for (r, w) in rows.iter() {
        let key = keys
            .iter()
            .map(|k| r.values[k.column].clone().path(&k.path))
            .collect::<Result<Vec<_>>>()?;
        let bucket = result.entry(key).or_default();
        *bucket = bucket.add(&Rows::from_changes([(r.clone(), w.clone())]));
    }
    Ok(result)
}
fn apply_buckets(
    state: &mut HashMap<Vec<Value>, Rows>,
    delta: HashMap<Vec<Value>, Rows>,
) -> Result<()> {
    for (key, changes) in delta {
        let rows = state.entry(key.clone()).or_default();
        *rows = rows.applied(&changes).map_err(error)?;
        if rows.iter().next().is_none() {
            state.remove(&key);
        }
    }
    Ok(())
}
