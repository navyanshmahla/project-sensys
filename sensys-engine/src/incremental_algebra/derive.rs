use super::ir::*;
use crate::logical_plan::ir::AggregateIr;

pub(crate) fn derive(graph: &Graph) -> Result<Program, String> {
    let mut formulas: Vec<Formula> = Vec::new();
    let mut streams = std::collections::BTreeMap::new();
    for (index, op) in graph.nodes.iter().enumerate() {
        let inputs = op.inputs();
        if inputs.iter().any(|id| id.0 >= index) {
            return Err(format!(
                "node {index}: input must reference an earlier node"
            ));
        }
        let row_width = |id: NodeId| match formulas[id.0].shape {
            Shape::Rows(width) => Ok(width),
            Shape::Value => Err(format!("node {index}: expected row input")),
        };
        let check = |f: &Function, width, output| {
            if f.name.is_empty() || f.input_width != width || f.output != output {
                Err(format!(
                    "node {index}: incompatible function contract {}",
                    f.name
                ))
            } else {
                Ok(())
            }
        };
        let shape = match op {
            Operator::Scan {
                stream,
                width,
                status,
            } => {
                if stream.is_empty() {
                    return Err("empty stream name".into());
                }
                let key = (
                    stream.clone(),
                    *status == crate::logical_plan::ir::HistoricalStatusIr::Completed,
                );
                if streams
                    .insert(key, *width)
                    .is_some_and(|previous| previous != *width)
                {
                    return Err("conflicting schemas for the same source stream".into());
                }
                Shape::Rows(*width)
            }
            Operator::BindingRef { input } => {
                if !matches!(
                    graph.nodes[input.0],
                    Operator::Materialize {
                        mode: Mode::Array,
                        ..
                    }
                ) {
                    return Err("binding relation must reference an array materialization".into());
                }
                Shape::Rows(1)
            }
            Operator::Filter { input, predicate } | Operator::ScopedFilter { input, predicate } => {
                let width = row_width(*input)?;
                check(predicate, width, FunctionOutput::Predicate)?;
                Shape::Rows(width)
            }
            Operator::Join {
                left,
                right,
                predicate,
            } => {
                let width = row_width(*left)?
                    .checked_add(row_width(*right)?)
                    .ok_or("row width overflow")?;
                check(predicate, width, FunctionOutput::Predicate)?;
                Shape::Rows(width)
            }
            Operator::Project { input, projection } => {
                let FunctionOutput::Tuple(width) = projection.output else {
                    return Err("projection must return tuple".into());
                };
                check(projection, row_width(*input)?, projection.output)?;
                Shape::Rows(width)
            }
            Operator::Aggregate {
                input,
                keys,
                reductions,
            } => {
                let width = row_width(*input)?;
                let FunctionOutput::Tuple(key_width) = keys.output else {
                    return Err("group keys must return tuple".into());
                };
                check(keys, width, keys.output)?;
                if reductions.is_empty() && key_width == 0 {
                    return Err("empty global aggregation".into());
                }
                for r in reductions {
                    match (&r.function, &r.argument) {
                        (AggregateIr::Count, None) => (),
                        (AggregateIr::Sum | AggregateIr::Min | AggregateIr::Max, Some(arg)) => {
                            check(arg, width, FunctionOutput::Number)?
                        }
                        _ => return Err("invalid aggregate argument".into()),
                    }
                }
                Shape::Rows(
                    key_width
                        .checked_add(reductions.len())
                        .ok_or("row width overflow")?,
                )
            }
            Operator::TemporalFilter {
                input,
                step_column,
                time_column,
                scope,
            } => {
                let width = row_width(*input)?;
                if *step_column >= width || *time_column >= width {
                    return Err("temporal column out of bounds".into());
                }
                if matches!(scope, Scope::WithinTime(n) if n < &0.into()) {
                    return Err("negative temporal window".into());
                }
                Shape::Rows(width)
            }
            Operator::Sort {
                input,
                keys,
                descending,
            }
            | Operator::TopK {
                input,
                keys,
                descending,
                ..
            } => {
                let width = row_width(*input)?;
                check(keys, width, FunctionOutput::Tuple(descending.len()))?;
                Shape::Rows(width)
            }
            Operator::Limit { input, .. } | Operator::Distinct { input } => {
                Shape::Rows(row_width(*input)?)
            }
            Operator::Materialize { input, .. } => {
                if row_width(*input)? != 1 {
                    return Err("materialization requires one projected value per row".into());
                }
                Shape::Value
            }
        };
        let context_dependent = matches!(
            op,
            Operator::TemporalFilter { .. } | Operator::ScopedFilter { .. }
        ) || op.functions().iter().any(|f| f.context_dependent)
            || inputs.iter().any(|id| formulas[id.0].context_dependent);
        let may_fault = op.functions().iter().any(|f| f.effect == Effect::MayFault)
            || inputs.iter().any(|id| formulas[id.0].may_fault)
            || matches!(
                op,
                Operator::Materialize {
                    mode: Mode::Scalar | Mode::OptionalSingle,
                    ..
                }
            );
        let local_safe = !context_dependent && !may_fault;
        let old = |port| Equation::Input {
            port,
            version: Version::Old,
        };
        let delta = |port| Equation::Input {
            port,
            version: Version::Delta,
        };
        let apply = |args| Equation::Apply(args);
        let (recipe, state) = match op {
            Operator::Scan { .. } => (Recipe::SourceDelta, StateNeed::SourceRows),
            Operator::BindingRef { .. } => (Recipe::BindingRead, StateNeed::DemandCaches),
            Operator::Materialize { .. } => (Recipe::ValueReplacement, StateNeed::DemandCaches),
            _ if may_fault => (Recipe::Deferred, StateNeed::DeferredInputs),
            Operator::TemporalFilter { .. } | Operator::ScopedFilter { .. } => {
                (Recipe::ScopedReplacement, StateNeed::ScopedMembers)
            }
            _ if context_dependent => (Recipe::Deferred, StateNeed::DeferredInputs),
            Operator::Filter { .. } | Operator::Project { .. } if local_safe => {
                (Recipe::Equation(apply(vec![delta(0)])), StateNeed::None)
            }
            Operator::Join { .. } if local_safe => (
                Recipe::Equation(Equation::Add(vec![
                    apply(vec![delta(0), old(1)]),
                    apply(vec![old(0), delta(1)]),
                    apply(vec![delta(0), delta(1)]),
                ])),
                StateNeed::BothInputRelations,
            ),
            Operator::Aggregate { reductions, .. } => (
                Recipe::GroupReplacement {
                    updates: reductions
                        .iter()
                        .map(|r| match r.function {
                            AggregateIr::Count => AggregateUpdate::CountDelta,
                            AggregateIr::Sum => AggregateUpdate::SumDelta,
                            AggregateIr::Min | AggregateIr::Max => {
                                AggregateUpdate::RecomputeExtremum
                            }
                        })
                        .collect(),
                },
                if reductions
                    .iter()
                    .all(|r| matches!(r.function, AggregateIr::Count | AggregateIr::Sum))
                {
                    StateNeed::GroupCountsAndSums
                } else {
                    StateNeed::GroupMembers
                },
            ),
            Operator::Distinct { .. } => (
                Recipe::DistinctReplacement,
                StateNeed::MultiplicitiesAndRepresentatives,
            ),
            Operator::Sort { .. } | Operator::Limit { .. } | Operator::TopK { .. } => {
                (Recipe::OrderedReplacement, StateNeed::OrderedMembers)
            }
            _ => return Err(format!("unsupported derivation at node {index}")),
        };
        let presence = match op {
            Operator::Project { .. }
            | Operator::Sort { .. }
            | Operator::Distinct { .. }
            | Operator::Materialize {
                mode: Mode::Array | Mode::OptionalSingle,
                ..
            } => PresenceRule::Input,
            Operator::Limit { .. } | Operator::TopK { .. } => PresenceRule::InputUnlessZero,
            Operator::Materialize {
                mode: Mode::Scalar, ..
            } => PresenceRule::EvaluateValue,
            _ => PresenceRule::EvaluateRows,
        };
        formulas.push(Formula {
            shape,
            recipe,
            state,
            presence,
            context_dependent,
            may_fault,
        });
    }
    if graph.roots.iter().any(|id| id.0 >= formulas.len()) {
        return Err("unknown graph root".into());
    }
    Ok(Program {
        source: graph.clone(),
        formulas,
    })
}
