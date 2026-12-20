//! PolicyIR to core IR. Temporary: used to prove the core IR covers every
//! current feature, and removed once `.sensys` lowers to the core IR directly.
//!
//! Queries go through the logical planner, which already turns `QueryIr`
//! into an operator tree that agrees with the reference evaluator.
//!
//! | PolicyIR                     | core IR                                        |
//! |------------------------------|------------------------------------------------|
//! | `ToolSchemaIr`               | `tool_*` event kinds, one variant per tool     |
//! | `TriggerIr { tool }`         | trigger on `tool_proposed`, matching `tool`    |
//! | `ToolStream { tool, status }`| `Scan` of `tool_<status>`, matching `tool`     |
//! | temporal scope               | the scan's window                              |
//! | `EffectsIr`                  | `case`, emitted to the `decision` output       |
//! | `RuntimeDefaultsIr`          | `decision` default, `RuntimeSettings`          |
//! | `AggregateIr`                | aggregate names                                |

use super::eval::{CoreEvent, CoreInput};
use super::ext::output::decision;
use super::ext::Registry;
use super::ir::*;
use super::validate::used_extensions;
use crate::logical_plan::ir::{
    LogicalExpr, LogicalOperator, LogicalPolicyPlan, LogicalSortKeyKind, LogicalTemporalScope,
    MaterializeMode,
};
use crate::logical_plan::planner::build_logical_plan;
use crate::optimizer::reference::{Event, EventStatus, Input};
use crate::policy_ir::*;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const DECISION: &str = "decision";
pub(crate) const PROPOSED: &str = "tool_proposed";
pub(crate) const COMPLETED: &str = "tool_completed";
pub(crate) const FAILED: &str = "tool_failed";

pub(crate) fn translate_program(
    program: &CompiledPolicyProgramIr,
    registry: &Registry,
) -> Result<CoreProgram, String> {
    let plan = build_logical_plan(program).map_err(|e| e.to_string())?;
    let rules = plan
        .bundle
        .policies
        .iter()
        .map(translate_policy)
        .collect::<Result<Vec<_>, _>>()?;
    let decision_literal = |d: DecisionIr| LiteralIr::String(decision::value(d).into());
    let mut core = CoreProgram {
        version: CORE_IR_VERSION,
        id: program.bundle.policy_bundle_id.clone(),
        label: program.bundle.version.clone(),
        environment_id: program.bundle.environment_id.clone(),
        event_kinds: tool_event_kinds(&program.tool_registry),
        environment: program
            .environment
            .as_ref()
            .map(|e| e.fields.clone())
            .unwrap_or_default(),
        agents: program.agents.clone(),
        outputs: vec![OutputDecl {
            name: DECISION.into(),
            kind: DECISION.into(),
            default: decision_literal(program.runtime.unmatched_tool),
        }],
        rules,
        runtime: RuntimeSettings {
            max_lateness: program.runtime.max_lateness.clone(),
            malformed: BTreeMap::from([(
                DECISION.into(),
                decision_literal(program.runtime.malformed_event),
            )]),
        },
        requires: Vec::new(),
    };
    core.requires = used_extensions(&core, registry);
    Ok(core)
}

/// Old events become log entries; the decided event is always a proposal.
pub(crate) fn translate_input(input: &Input) -> CoreInput {
    CoreInput {
        event: translate_event(&input.event, Some(PROPOSED)),
        history: input
            .history
            .iter()
            .map(|e| translate_event(e, None))
            .collect(),
        environment: input.environment.clone(),
    }
}

fn translate_event(event: &Event, kind: Option<&str>) -> CoreEvent {
    let status_kind = match event.status {
        EventStatus::Proposed => PROPOSED,
        EventStatus::Completed => COMPLETED,
        EventStatus::Failed => FAILED,
    };
    CoreEvent {
        kind: kind.unwrap_or(status_kind).into(),
        step: event.step,
        time: event.timestamp.clone(),
        id: event.tool_call_id.clone(),
        value: event.value(),
    }
}

fn field(name: &str, ty: TypeIr, optional: bool) -> FieldSchemaIr {
    FieldSchemaIr {
        name: name.into(),
        ty,
        optional,
        default: None,
    }
}

fn object(fields: &[FieldSchemaIr]) -> TypeIr {
    TypeIr::Object {
        fields: fields.to_vec(),
    }
}

fn tool_event_kinds(tools: &[ToolSchemaIr]) -> Vec<EventKindDecl> {
    let common = vec![
        field("tool", TypeIr::String, false),
        field("status", TypeIr::String, false),
        field("tool_call_id", TypeIr::String, false),
        field("step", TypeIr::Number, false),
        field(
            "metadata",
            object(&[
                field("agent_id", TypeIr::String, false),
                field("run_id", TypeIr::String, false),
                field("timestamp", TypeIr::Timestamp, false),
            ]),
            false,
        ),
    ];
    let kind = |name: &str, extra: &dyn Fn(&ToolSchemaIr) -> Vec<FieldSchemaIr>| EventKindDecl {
        name: name.into(),
        fields: common.clone(),
        key: Some("tool".into()),
        variants: tools
            .iter()
            .map(|t| EventVariant {
                key: t.name.clone(),
                fields: extra(t),
            })
            .collect(),
    };
    vec![
        kind(PROPOSED, &|t| vec![field("args", object(&t.args), false)]),
        kind(COMPLETED, &|t| {
            vec![
                field("args", object(&t.args), false),
                field("result", object(&t.result), false),
            ]
        }),
        kind(FAILED, &|t| {
            vec![
                field("args", object(&t.args), false),
                field("error", TypeIr::Any, true),
            ]
        }),
    ]
}

fn tool_match(tool: &str) -> FieldMatch {
    FieldMatch {
        path: vec!["tool".into()],
        value: LiteralIr::String(tool.into()),
    }
}

fn translate_policy(policy: &LogicalPolicyPlan) -> Result<Rule, String> {
    let decision_literal = |d: DecisionIr| LiteralIr::String(decision::value(d).into());
    // A temporal filter over a scan becomes the scan's window.
    let mut windowed = BTreeSet::new();
    let by_id: BTreeMap<_, _> = policy.nodes.iter().map(|n| (n.id, &n.operator)).collect();
    for node in &policy.nodes {
        if let LogicalOperator::TemporalFilter { input, .. } = &node.operator {
            if !matches!(by_id.get(input), Some(LogicalOperator::Scan { .. })) {
                return Err(format!(
                    "policy `{}`: temporal filter not over a scan",
                    policy.policy_id
                ));
            }
            windowed.insert(*input);
        }
    }
    let mut nodes = Vec::new();
    for node in &policy.nodes {
        if windowed.contains(&node.id) {
            continue;
        }
        let id = NodeId(node.id.0);
        let op = match &node.operator {
            LogicalOperator::Scan {
                tool,
                status,
                alias,
                required_fields,
            } => {
                if required_fields.is_some() {
                    return Err("scan projection is an optimizer rewrite, not a policy".into());
                }
                scan(tool, *status, alias, None)
            }
            LogicalOperator::TemporalFilter { input, scope } => {
                let Some(LogicalOperator::Scan {
                    tool,
                    status,
                    alias,
                    ..
                }) = by_id.get(input)
                else {
                    unreachable!("checked above");
                };
                let window = match scope {
                    LogicalTemporalScope::Before { anchor } => Window::Before {
                        anchor: expr(anchor),
                    },
                    LogicalTemporalScope::WithinSteps { steps } => {
                        Window::WithinSteps { steps: *steps }
                    }
                    LogicalTemporalScope::WithinDuration { nanoseconds } => {
                        Window::WithinDuration {
                            nanoseconds: nanoseconds.clone(),
                        }
                    }
                };
                scan(tool, *status, alias, Some(window))
            }
            LogicalOperator::BindingRef {
                binding_name,
                alias,
                ..
            } => Op::LetRef {
                name: binding_name.clone(),
                alias: alias.clone(),
            },
            LogicalOperator::Filter {
                input, predicate, ..
            } => Op::Filter {
                input: NodeId(input.0),
                predicate: expr(predicate),
            },
            LogicalOperator::Join {
                left,
                right,
                predicate,
            } => Op::Join {
                left: NodeId(left.0),
                right: NodeId(right.0),
                predicate: expr(predicate),
            },
            LogicalOperator::Aggregate {
                input,
                group_keys,
                aggregates,
            } => Op::Aggregate {
                input: NodeId(input.0),
                keys: group_keys
                    .iter()
                    .map(|k| GroupKey {
                        slot: k.slot.0,
                        expr: expr(&k.expression),
                    })
                    .collect(),
                aggregates: aggregates
                    .iter()
                    .map(|a| AggregateCall {
                        slot: a.slot.0,
                        function: aggregate_name(a.function).into(),
                        argument: a.argument.as_ref().map(expr),
                    })
                    .collect(),
            },
            LogicalOperator::Sort { input, keys } => Op::Sort {
                input: NodeId(input.0),
                keys: keys.iter().map(sort_key).collect(),
            },
            LogicalOperator::TopK { input, keys, count } => Op::TopK {
                input: NodeId(input.0),
                keys: keys.iter().map(sort_key).collect(),
                count: *count,
            },
            LogicalOperator::Limit { input, count } => Op::Limit {
                input: NodeId(input.0),
                count: *count,
            },
            LogicalOperator::Project { input, expression } => Op::Project {
                input: NodeId(input.0),
                expr: expr(expression),
            },
            LogicalOperator::Distinct { input } => Op::Distinct {
                input: NodeId(input.0),
            },
            LogicalOperator::Materialize { input, mode, .. } => Op::Materialize {
                input: NodeId(input.0),
                mode: match mode {
                    MaterializeMode::Scalar => Cardinality::Scalar,
                    MaterializeMode::OptionalSingle => Cardinality::OptionalSingle,
                    MaterializeMode::Array => Cardinality::Array,
                },
            },
        };
        nodes.push(Node { id, op });
    }
    Ok(Rule {
        id: policy.policy_id.clone(),
        description: policy.description.clone(),
        trigger: Trigger {
            kind: PROPOSED.into(),
            matching: vec![tool_match(&policy.trigger.tool)],
            filters: policy.trigger.filters.iter().map(expr).collect(),
        },
        lets: policy
            .bindings
            .iter()
            .map(|b| Let {
                name: b.name.clone(),
                root: NodeId(b.root.0),
                result_type: b.result_type.clone(),
            })
            .collect(),
        nodes,
        check: policy
            .requirements
            .iter()
            .map(|r| expr(&r.expression))
            .collect(),
        case: Case {
            pass: decision_literal(policy.effects.on_pass),
            fail: decision_literal(policy.effects.on_fail),
            missing: decision_literal(policy.effects.on_missing),
            error: decision_literal(policy.effects.on_error),
        },
        emit: DECISION.into(),
    })
}

fn scan(tool: &str, status: HistoricalStatusIr, alias: &str, window: Option<Window>) -> Op {
    Op::Scan {
        kind: match status {
            HistoricalStatusIr::Completed => COMPLETED,
            HistoricalStatusIr::Failed => FAILED,
        }
        .into(),
        alias: alias.into(),
        matching: vec![tool_match(tool)],
        window,
    }
}

fn aggregate_name(function: AggregateIr) -> &'static str {
    match function {
        AggregateIr::Count => "count",
        AggregateIr::Sum => "sum",
        AggregateIr::Min => "min",
        AggregateIr::Max => "max",
    }
}

fn sort_key(key: &crate::logical_plan::ir::LogicalSortKey) -> SortKey {
    SortKey {
        key: match &key.key {
            LogicalSortKeyKind::Expression { expression } => SortKeyKind::Expr {
                expr: expr(expression),
            },
            LogicalSortKeyKind::Stable { alias, key } => {
                let alias = alias.clone();
                match key {
                    StableKeyIr::Step => SortKeyKind::EventStep { alias },
                    StableKeyIr::ToolCallId => SortKeyKind::EventId { alias },
                    StableKeyIr::BindingPosition => SortKeyKind::Position { alias },
                }
            }
        },
        direction: key.direction,
    }
}

fn expr(e: &LogicalExpr) -> CoreExpr {
    let boxed = |e: &LogicalExpr| Box::new(expr(e));
    match e {
        LogicalExpr::Literal { value } => CoreExpr::Literal {
            value: value.clone(),
        },
        LogicalExpr::Path { root, segments } => CoreExpr::Path {
            root: match root {
                PathRootIr::Event => PathRoot::Event,
                PathRootIr::Environment => PathRoot::Environment,
                PathRootIr::Alias(n) => PathRoot::Alias(n.clone()),
                PathRootIr::Binding(n) => PathRoot::Let(n.clone()),
                PathRootIr::Variable(n) => PathRoot::Variable(n.clone()),
            },
            segments: segments.clone(),
        },
        LogicalExpr::Array { items } => CoreExpr::Array {
            items: items.iter().map(expr).collect(),
        },
        LogicalExpr::Record { fields } => CoreExpr::Record {
            fields: fields
                .iter()
                .map(|f| RecordField {
                    name: f.name.clone(),
                    value: expr(&f.value),
                })
                .collect(),
        },
        LogicalExpr::Unary { op, expression } => CoreExpr::Unary {
            op: *op,
            expr: boxed(expression),
        },
        LogicalExpr::Binary { op, left, right } => CoreExpr::Binary {
            op: *op,
            left: boxed(left),
            right: boxed(right),
        },
        LogicalExpr::GroupSlot { slot } => CoreExpr::GroupKey { slot: slot.0 },
        LogicalExpr::AggregateSlot { slot } => CoreExpr::AggregateValue { slot: slot.0 },
        LogicalExpr::CollectionQuantifier {
            quantifier,
            variable,
            collection,
            predicate,
        } => CoreExpr::Quantifier {
            quantifier: *quantifier,
            variable: variable.clone(),
            collection: boxed(collection),
            predicate: boxed(predicate),
        },
    }
}
