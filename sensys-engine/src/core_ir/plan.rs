//! Core IR to the logical plan, so the existing optimizer, incremental and
//! physical planners run on core programs.
//!
//! The planners know tool events and the `decision` output. A program using
//! anything else (another output kind, other event kinds, a function) is not
//! plannable yet: it still runs on the reference evaluator.

use super::ext::output::decision;
use super::ir::*;
use super::tools::{declared_tools, matched_tool, COMPLETED, FAILED, PROPOSED};
use crate::logical_plan::ir::*;
use crate::core_ir::ir::{DecisionIr, LiteralIr};
use crate::logical_plan::ir::{AggregateIr, EnvironmentSchemaIr, HistoricalStatusIr, PathRootIr, RuntimeDefaultsIr, StableKeyIr};
use crate::policy_ir::{POLICY_IR_VERSION};
use std::collections::BTreeMap;

const DECISION: &str = "decision";

pub(crate) fn to_logical(program: &CoreProgram) -> Result<LogicalProgramPlan, String> {
    let [output] = program.outputs.as_slice() else {
        return Err("not plannable yet: planners support exactly one `decision` output".into());
    };
    if output.kind != DECISION {
        return Err(format!("not plannable yet: output kind `{}`", output.kind));
    }
    if let Some(kind) = program
        .event_kinds
        .iter()
        .find(|k| ![PROPOSED, COMPLETED, FAILED].contains(&k.name.as_str()))
    {
        return Err(format!("not plannable yet: event kind `{}`", kind.name));
    }
    let tools =
        declared_tools(&program.event_kinds).ok_or("not plannable yet: no tool event kinds")?;
    let malformed = match program.runtime.malformed.get(&output.name) {
        Some(value) => to_decision(value)?,
        None => DecisionIr::Block,
    };
    Ok(LogicalProgramPlan {
        plan_version: LOGICAL_PLAN_VERSION,
        source_ir_version: POLICY_IR_VERSION,
        catalog: LogicalCatalog {
            tools,
            environment: (!program.environment.is_empty()).then(|| EnvironmentSchemaIr {
                fields: program.environment.clone(),
            }),
            agents: program.agents.clone(),
        },
        runtime: RuntimeDefaultsIr {
            unmatched_tool: to_decision(&output.default)?,
            malformed_event: malformed,
            // Already applied to each rule's case; planners never read these.
            missing_value: DecisionIr::Block,
            evaluation_error: DecisionIr::Block,
            max_lateness: program.runtime.max_lateness.clone(),
        },
        bundle: LogicalBundlePlan {
            policy_bundle_id: program.id.clone(),
            version: program.label.clone(),
            environment_id: program.environment_id.clone(),
            policies: program
                .rules
                .iter()
                .map(|r| rule(r, &output.name).map_err(|e| format!("rule `{}`: {e}", r.id)))
                .collect::<Result<_, _>>()?,
        },
    })
}

fn to_decision(value: &LiteralIr) -> Result<DecisionIr, String> {
    [
        DecisionIr::Allow,
        DecisionIr::Warn,
        DecisionIr::RequireHumanApproval,
        DecisionIr::Block,
    ]
    .into_iter()
    .find(|d| matches!(value, LiteralIr::String(s) if s == decision::value(*d)))
    .ok_or_else(|| format!("`{value:?}` is not a decision"))
}

/// A tool narrowed by exactly one `tool` match and nothing else.
fn only_tool(matching: &[FieldMatch]) -> Result<String, String> {
    match (matching.len(), matched_tool(matching)) {
        (1, Some(tool)) => Ok(tool.into()),
        _ => Err("not plannable yet: matching other than one `tool` field".into()),
    }
}

fn rule(rule: &Rule, output: &str) -> Result<LogicalPolicyPlan, String> {
    if rule.emit != output {
        return Err(format!("emits to `{}`", rule.emit));
    }
    if rule.trigger.kind != PROPOSED {
        return Err(format!(
            "not plannable yet: trigger on `{}`",
            rule.trigger.kind
        ));
    }
    let mut builder = Builder::default();
    for node in &rule.nodes {
        builder.node(rule, node)?;
    }
    let bindings = rule
        .lets
        .iter()
        .enumerate()
        .map(|(i, l)| {
            Ok(LogicalBindingPlan {
                id: BindingPlanId(i as u32),
                name: l.name.clone(),
                root: builder.id(l.root)?,
                result_type: l.result_type.clone(),
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(LogicalPolicyPlan {
        policy_id: rule.id.clone(),
        description: rule.description.clone(),
        trigger: TriggerPlan {
            tool: only_tool(&rule.trigger.matching)?,
            filters: rule
                .trigger
                .filters
                .iter()
                .map(expr)
                .collect::<Result<_, _>>()?,
        },
        bindings,
        requirements: rule
            .check
            .iter()
            .enumerate()
            .map(|(i, e)| {
                Ok(RequirementPlan {
                    ordinal: i as u32,
                    expression: expr(e)?,
                })
            })
            .collect::<Result<_, String>>()?,
        effects: LogicalEffects {
            on_pass: to_decision(&rule.case.pass)?,
            on_fail: to_decision(&rule.case.fail)?,
            on_missing: to_decision(&rule.case.missing)?,
            on_error: to_decision(&rule.case.error)?,
        },
        nodes: builder.nodes,
    })
}

/// Logical nodes are numbered in push order, as the planner numbers them.
#[derive(Default)]
struct Builder {
    nodes: Vec<PlanNode>,
    ids: BTreeMap<NodeId, PlanNodeId>,
    aggregates: BTreeMap<NodeId, ()>,
}

impl Builder {
    fn id(&self, id: NodeId) -> Result<PlanNodeId, String> {
        self.ids
            .get(&id)
            .copied()
            .ok_or_else(|| format!("node {} used before it is defined", id.0))
    }

    fn push(&mut self, operator: LogicalOperator) -> PlanNodeId {
        let id = PlanNodeId(self.nodes.len() as u32);
        self.nodes.push(PlanNode { id, operator });
        id
    }

    fn node(&mut self, rule: &Rule, node: &Node) -> Result<(), String> {
        let operator = match &node.op {
            Op::Scan {
                kind,
                alias,
                matching,
                window,
            } => {
                let status = match kind.as_str() {
                    COMPLETED => HistoricalStatusIr::Completed,
                    FAILED => HistoricalStatusIr::Failed,
                    other => return Err(format!("not plannable yet: scan of `{other}`")),
                };
                let scan = LogicalOperator::Scan {
                    tool: only_tool(matching)?,
                    status,
                    alias: alias.clone(),
                    required_fields: None,
                };
                match window {
                    None => scan,
                    Some(window) => {
                        let input = self.push(scan);
                        LogicalOperator::TemporalFilter {
                            input,
                            scope: match window {
                                Window::Before { anchor } => LogicalTemporalScope::Before {
                                    anchor: expr(anchor)?,
                                },
                                Window::WithinSteps { steps } => {
                                    LogicalTemporalScope::WithinSteps { steps: *steps }
                                }
                                Window::WithinDuration { nanoseconds } => {
                                    LogicalTemporalScope::WithinDuration {
                                        nanoseconds: nanoseconds.clone(),
                                    }
                                }
                            },
                        }
                    }
                }
            }
            Op::LetRef { name, alias } => {
                let (index, declared) = rule
                    .lets
                    .iter()
                    .enumerate()
                    .find(|(_, l)| &l.name == name)
                    .ok_or_else(|| format!("unknown let `{name}`"))?;
                LogicalOperator::BindingRef {
                    binding: BindingPlanId(index as u32),
                    binding_name: name.clone(),
                    binding_root: self.id(declared.root)?,
                    alias: alias.clone(),
                }
            }
            Op::Filter { input, predicate } => LogicalOperator::Filter {
                input: self.id(*input)?,
                // A filter right above an aggregate (or above such a filter) is HAVING.
                phase: if self.aggregates.contains_key(input) {
                    FilterPhase::Having
                } else {
                    FilterPhase::Where
                },
                predicate: expr(predicate)?,
            },
            Op::Join {
                left,
                right,
                predicate,
            } => LogicalOperator::Join {
                left: self.id(*left)?,
                right: self.id(*right)?,
                predicate: expr(predicate)?,
            },
            Op::Aggregate {
                input,
                keys,
                aggregates,
            } => LogicalOperator::Aggregate {
                input: self.id(*input)?,
                group_keys: keys
                    .iter()
                    .map(|k| {
                        Ok(LogicalGroupKey {
                            slot: GroupSlotId(k.slot),
                            expression: expr(&k.expr)?,
                        })
                    })
                    .collect::<Result<_, String>>()?,
                aggregates: aggregates
                    .iter()
                    .map(|a| {
                        Ok(LogicalAggregate {
                            slot: AggregateSlotId(a.slot),
                            function: aggregate(&a.function)?,
                            argument: a.argument.as_ref().map(expr).transpose()?,
                        })
                    })
                    .collect::<Result<_, String>>()?,
            },
            Op::Sort { input, keys } => LogicalOperator::Sort {
                input: self.id(*input)?,
                keys: keys.iter().map(sort_key).collect::<Result<_, _>>()?,
            },
            Op::TopK { input, keys, count } => LogicalOperator::TopK {
                input: self.id(*input)?,
                keys: keys.iter().map(sort_key).collect::<Result<_, _>>()?,
                count: *count,
            },
            Op::Limit { input, count } => LogicalOperator::Limit {
                input: self.id(*input)?,
                count: *count,
            },
            Op::Project { input, expr: e } => LogicalOperator::Project {
                input: self.id(*input)?,
                expression: expr(e)?,
            },
            Op::Distinct { input } => LogicalOperator::Distinct {
                input: self.id(*input)?,
            },
            Op::Materialize { input, mode } => LogicalOperator::Materialize {
                input: self.id(*input)?,
                mode: match mode {
                    Cardinality::Scalar => MaterializeMode::Scalar,
                    Cardinality::OptionalSingle => MaterializeMode::OptionalSingle,
                    Cardinality::Array => MaterializeMode::Array,
                },
                result_type: rule
                    .lets
                    .iter()
                    .find(|l| l.root == node.id)
                    .map(|l| l.result_type.clone())
                    .ok_or("materialize that is not a let's root")?,
            },
        };
        let is_aggregate = matches!(node.op, Op::Aggregate { .. })
            || matches!(&node.op, Op::Filter { input, .. } if self.aggregates.contains_key(input));
        let id = self.push(operator);
        self.ids.insert(node.id, id);
        if is_aggregate {
            self.aggregates.insert(node.id, ());
        }
        Ok(())
    }
}

fn aggregate(name: &str) -> Result<AggregateIr, String> {
    Ok(match name {
        "count" => AggregateIr::Count,
        "sum" => AggregateIr::Sum,
        "min" => AggregateIr::Min,
        "max" => AggregateIr::Max,
        other => return Err(format!("not plannable yet: aggregate `{other}`")),
    })
}

fn sort_key(key: &SortKey) -> Result<LogicalSortKey, String> {
    let stable = |alias: &String, key| LogicalSortKeyKind::Stable {
        alias: alias.clone(),
        key,
    };
    Ok(LogicalSortKey {
        key: match &key.key {
            SortKeyKind::Expr { expr: e } => LogicalSortKeyKind::Expression {
                expression: expr(e)?,
            },
            SortKeyKind::EventStep { alias } => stable(alias, StableKeyIr::Step),
            SortKeyKind::EventId { alias } => stable(alias, StableKeyIr::ToolCallId),
            SortKeyKind::Position { alias } => stable(alias, StableKeyIr::BindingPosition),
        },
        direction: key.direction,
    })
}

fn expr(e: &CoreExpr) -> Result<LogicalExpr, String> {
    let boxed = |e: &CoreExpr| expr(e).map(Box::new);
    Ok(match e {
        CoreExpr::Literal { value } => LogicalExpr::Literal {
            value: value.clone(),
        },
        CoreExpr::Path { root, segments } => LogicalExpr::Path {
            root: match root {
                PathRoot::Event => PathRootIr::Event,
                PathRoot::Environment => PathRootIr::Environment,
                PathRoot::Alias(n) => PathRootIr::Alias(n.clone()),
                PathRoot::Let(n) => PathRootIr::Binding(n.clone()),
                PathRoot::Variable(n) => PathRootIr::Variable(n.clone()),
            },
            segments: segments.clone(),
        },
        CoreExpr::Array { items } => LogicalExpr::Array {
            items: items.iter().map(expr).collect::<Result<_, _>>()?,
        },
        CoreExpr::Record { fields } => LogicalExpr::Record {
            fields: fields
                .iter()
                .map(|f| {
                    Ok(LogicalRecordField {
                        name: f.name.clone(),
                        value: expr(&f.value)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        },
        CoreExpr::Unary { op, expr: inner } => LogicalExpr::Unary {
            op: *op,
            expression: boxed(inner)?,
        },
        CoreExpr::Binary { op, left, right } => LogicalExpr::Binary {
            op: *op,
            left: boxed(left)?,
            right: boxed(right)?,
        },
        CoreExpr::Quantifier {
            quantifier,
            variable,
            collection,
            predicate,
        } => LogicalExpr::CollectionQuantifier {
            quantifier: *quantifier,
            variable: variable.clone(),
            collection: boxed(collection)?,
            predicate: boxed(predicate)?,
        },
        CoreExpr::GroupKey { slot } => LogicalExpr::GroupSlot {
            slot: GroupSlotId(*slot),
        },
        CoreExpr::AggregateValue { slot } => LogicalExpr::AggregateSlot {
            slot: AggregateSlotId(*slot),
        },
        CoreExpr::Call { function, .. } => {
            return Err(format!("not plannable yet: function `{function}`"))
        }
    })
}
