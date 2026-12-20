//! SQL-shaped queries over core expressions, planned into core operator
//! nodes. `.sensys` `LET` queries lower to a `Query`; tests build them
//! directly.
//!
//! Nodes come out in this order: scans (with their window) and joins,
//! `WHERE` filters, the aggregate, `HAVING`, the sort (explicit keys, then
//! stable tie-breakers or group keys), `LIMIT 1` for `LATEST`/`FIRST`, the
//! projection, `DISTINCT`, and the materialize that gives the let its
//! cardinality.
//!
//! Aggregates inside query expressions are written as calls to placeholder
//! names (`aggregate`), so expressions compare structurally (group keys,
//! repeated aggregates); planning replaces them with slots.
//!
//! Queries are also JSON, for front ends that send drafts (`core_ir::draft`):
//!
//! ```json
//! { "mode": "scalar",
//!   "value": { "kind": "call", "function": "@sum", "args": [<expr>] },
//!   "from": { "source": { "source": "tool", "tool": "pay", "status": "completed" },
//!             "alias": "p", "window": { "window": "within_steps", "steps": 10 } },
//!   "joins": [{ "relation": <relation>, "on": <expr> }],
//!   "filters": [<expr>], "window": <window>, "group_by": [<expr>],
//!   "having": <expr>, "order_by": [{ "expr": <expr>, "direction": "desc" }] }
//! ```
//!
//! `mode` is `scalar`, `latest`, `first`, `all` or `distinct`. A let source
//! is `{ "source": "let", "name": "rows" }`. `{ "source": "events", "kind":
//! "message", "matching": [..] }` reads any kind of event. Everything after `from` may be
//! left out.

use crate::core_ir::ir::NodeId;
use crate::core_ir::ir::*;
use crate::core_ir::tools::{tool_scan, ToolStatus};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SelectMode {
    /// One value: a global aggregate.
    Scalar,
    /// The newest row, if any.
    Latest,
    /// The first row in order, if any.
    First,
    All,
    /// All rows, without repeats.
    Distinct,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub(crate) enum Source {
    Tool {
        tool: String,
        status: ToolStatus,
    },
    /// History events of any kind, narrowed by field equalities: every
    /// tool's completed calls, or messages.
    Events {
        kind: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        matching: Vec<FieldMatch>,
    },
    /// The rows of an earlier array let.
    Let {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Relation {
    pub source: Source,
    pub alias: String,
    /// Overrides the query's window for this tool stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<Window>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Join {
    pub relation: Relation,
    pub on: CoreExpr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OrderKey {
    pub expr: CoreExpr,
    pub direction: OrderDirectionIr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub mode: SelectMode,
    pub value: CoreExpr,
    pub from: Relation,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joins: Vec<Join>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<CoreExpr>,
    /// The default window of every tool stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<Window>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_by: Vec<CoreExpr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub having: Option<CoreExpr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order_by: Vec<OrderKey>,
}

const AGGREGATES: [&str; 4] = ["count", "sum", "min", "max"];

/// An aggregate in a query expression. `@` keeps the placeholder apart
/// from real functions.
pub(crate) fn aggregate(function: &str, argument: Option<CoreExpr>) -> CoreExpr {
    CoreExpr::Call {
        function: format!("@{function}"),
        args: argument.into_iter().collect(),
    }
}

fn aggregate_name(function: &str) -> Option<&str> {
    function
        .strip_prefix('@')
        .filter(|f| AGGREGATES.contains(f))
}

/// Distinct aggregates, in first-seen order: their slots.
pub(crate) fn collect_aggregates(e: &CoreExpr, out: &mut Vec<(String, Option<CoreExpr>)>) {
    if let CoreExpr::Call { function, args } = e {
        if let Some(name) = aggregate_name(function) {
            let entry = (name.to_string(), args.first().cloned());
            if !out.contains(&entry) {
                out.push(entry);
            }
            return;
        }
    }
    for child in e.children() {
        collect_aggregates(child, out);
    }
}

fn has_aggregate(e: &CoreExpr) -> bool {
    let mut found = Vec::new();
    collect_aggregates(e, &mut found);
    !found.is_empty()
}

/// Plans a query into `nodes`, numbering them in push order. `lets` are the
/// lets declared before this one.
pub(crate) fn plan_query(q: &Query, lets: &[Let], nodes: &mut Vec<Node>) -> Result<NodeId, String> {
    Planner { lets, nodes }.query(q)
}

struct Planner<'a> {
    lets: &'a [Let],
    nodes: &'a mut Vec<Node>,
}

impl Planner<'_> {
    fn push(&mut self, op: Op) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(Node { id, op });
        id
    }

    fn query(&mut self, q: &Query) -> Result<NodeId, String> {
        check_shape(q)?;
        for e in q
            .filters
            .iter()
            .chain(&q.group_by)
            .chain(q.joins.iter().map(|j| &j.on))
        {
            if has_aggregate(e) {
                return Err("aggregate used outside an aggregate query stage".into());
            }
        }
        let relations = || std::iter::once(&q.from).chain(q.joins.iter().map(|j| &j.relation));
        if q.window.is_some() && !relations().any(|r| !matches!(r.source, Source::Let { .. })) {
            return Err("query-level temporal scope has no raw tool stream to constrain".into());
        }
        let mut root = self.relation(&q.from, q.window.as_ref())?;
        for join in &q.joins {
            let right = self.relation(&join.relation, q.window.as_ref())?;
            root = self.push(Op::Join {
                left: root,
                right,
                predicate: join.on.clone(),
            });
        }
        for filter in &q.filters {
            root = self.push(Op::Filter {
                input: root,
                predicate: filter.clone(),
            });
        }

        let mut aggregates = Vec::new();
        for e in std::iter::once(&q.value)
            .chain(q.having.iter())
            .chain(q.order_by.iter().map(|k| &k.expr))
        {
            collect_aggregates(e, &mut aggregates);
        }
        let aggregating = !q.group_by.is_empty() || !aggregates.is_empty();
        let post = |e: &CoreExpr| {
            if aggregating {
                post_aggregate(e, &q.group_by, &aggregates)
            } else {
                Ok(e.clone())
            }
        };
        if aggregating {
            let keys = q
                .group_by
                .iter()
                .enumerate()
                .map(|(i, e)| GroupKey {
                    slot: i as u32,
                    expr: e.clone(),
                })
                .collect();
            let calls = aggregates
                .iter()
                .enumerate()
                .map(|(i, (function, argument))| AggregateCall {
                    slot: i as u32,
                    function: function.clone(),
                    argument: argument.clone(),
                })
                .collect();
            root = self.push(Op::Aggregate {
                input: root,
                keys,
                aggregates: calls,
            });
        }
        if let Some(having) = &q.having {
            root = self.push(Op::Filter {
                input: root,
                predicate: post(having)?,
            });
        }

        let mut keys = Vec::new();
        for k in &q.order_by {
            keys.push(SortKey {
                key: SortKeyKind::Expr {
                    expr: post(&k.expr)?,
                },
                direction: k.direction,
            });
        }
        if q.group_by.is_empty() {
            if !aggregating {
                let dir = if q.mode == SelectMode::Latest {
                    OrderDirectionIr::Desc
                } else {
                    OrderDirectionIr::Asc
                };
                for r in relations() {
                    let alias = r.alias.clone();
                    match r.source {
                        Source::Tool { .. } | Source::Events { .. } => {
                            keys.push(SortKey {
                                key: SortKeyKind::EventStep {
                                    alias: alias.clone(),
                                },
                                direction: dir,
                            });
                            keys.push(SortKey {
                                key: SortKeyKind::EventId { alias },
                                direction: OrderDirectionIr::Asc,
                            });
                        }
                        Source::Let { .. } => keys.push(SortKey {
                            key: SortKeyKind::Position { alias },
                            direction: dir,
                        }),
                    }
                }
            }
        } else {
            for slot in 0..q.group_by.len() as u32 {
                let key = SortKeyKind::Expr {
                    expr: CoreExpr::GroupKey { slot },
                };
                if !keys.iter().any(|k| k.key == key) {
                    keys.push(SortKey {
                        key,
                        direction: OrderDirectionIr::Asc,
                    });
                }
            }
        }
        if !keys.is_empty() {
            root = self.push(Op::Sort { input: root, keys });
        }
        if matches!(q.mode, SelectMode::Latest | SelectMode::First) {
            root = self.push(Op::Limit {
                input: root,
                count: 1,
            });
        }
        root = self.push(Op::Project {
            input: root,
            expr: post(&q.value)?,
        });
        if q.mode == SelectMode::Distinct {
            root = self.push(Op::Distinct { input: root });
        }
        let mode = match q.mode {
            SelectMode::Scalar => Cardinality::Scalar,
            SelectMode::Latest | SelectMode::First => Cardinality::OptionalSingle,
            SelectMode::All | SelectMode::Distinct => Cardinality::Array,
        };
        Ok(self.push(Op::Materialize { input: root, mode }))
    }

    fn relation(&mut self, r: &Relation, query_window: Option<&Window>) -> Result<NodeId, String> {
        match &r.source {
            Source::Tool { .. } | Source::Events { .. } => {
                let window = r.window.as_ref().or(query_window).cloned();
                if let Some(Window::Before { anchor }) = &window {
                    let step = CoreExpr::Path {
                        root: PathRoot::Event,
                        segments: vec!["step".into()],
                    };
                    if *anchor != step {
                        return Err("BEFORE anchor must be exactly `event.step`".into());
                    }
                }
                Ok(self.push(match &r.source {
                    Source::Tool { tool, status } => {
                        if *status == ToolStatus::Proposed {
                            return Err("history reads completed or failed calls, not proposals".into());
                        }
                        tool_scan(tool, *status, &r.alias, window)
                    }
                    Source::Events { kind, matching } => {
                        if kind == ToolStatus::Proposed.kind() {
                            return Err("history reads completed or failed calls, not proposals".into());
                        }
                        Op::Scan {
                            kind: kind.clone(),
                            alias: r.alias.clone(),
                            matching: matching.clone(),
                            window,
                        }
                    }
                    Source::Let { .. } => unreachable!("matched above"),
                }))
            }
            Source::Let { name } => {
                if r.window.is_some() {
                    return Err(format!(
                        "binding relation `{name}` cannot have a temporal scope"
                    ));
                }
                let Some(known) = self.lets.iter().find(|l| &l.name == name) else {
                    return Err(format!("unknown or forward binding `{name}`"));
                };
                if !matches!(known.result_type, TypeIr::Array { .. }) {
                    return Err(format!("binding `{name}` is not relation-valued"));
                }
                Ok(self.push(Op::LetRef {
                    name: name.clone(),
                    alias: r.alias.clone(),
                }))
            }
        }
    }
}

/// Select modes and the aggregation they allow.
fn check_shape(q: &Query) -> Result<(), String> {
    let has_aggregate = has_aggregate(&q.value)
        || q.having.as_ref().is_some_and(has_aggregate)
        || q.order_by.iter().any(|k| has_aggregate(&k.expr));
    let grouped = !q.group_by.is_empty();
    let message = match q.mode {
        SelectMode::Scalar if !has_aggregate || grouped => {
            "scalar SELECT requires a global aggregate without GROUP BY"
        }
        SelectMode::Latest
            if matches!(q.from.source, Source::Let { .. })
                || grouped
                || has_aggregate
                || !q.order_by.is_empty() =>
        {
            "LATEST requires an ungrouped raw primary stream without explicit ordering"
        }
        SelectMode::First | SelectMode::All if has_aggregate && !grouped => {
            "a global aggregate requires scalar SELECT"
        }
        SelectMode::Distinct if has_aggregate || grouped => {
            "DISTINCT cannot be grouped or aggregated"
        }
        _ if q.having.is_some() && !has_aggregate && !grouped => {
            "HAVING requires grouping or aggregation"
        }
        _ => return Ok(()),
    };
    Err(message.into())
}

/// An expression after the aggregate stage: group keys and aggregates become
/// slots; rows are gone, so an alias path is an error.
fn post_aggregate(
    e: &CoreExpr,
    groups: &[CoreExpr],
    aggregates: &[(String, Option<CoreExpr>)],
) -> Result<CoreExpr, String> {
    if let Some(slot) = groups.iter().position(|g| g == e) {
        return Ok(CoreExpr::GroupKey { slot: slot as u32 });
    }
    let go = |e: &CoreExpr| post_aggregate(e, groups, aggregates);
    let boxed = |e: &CoreExpr| go(e).map(Box::new);
    Ok(match e {
        CoreExpr::Call { function, args } if aggregate_name(function).is_some() => {
            let entry = (
                aggregate_name(function).unwrap_or_default().to_string(),
                args.first().cloned(),
            );
            let slot = aggregates
                .iter()
                .position(|a| *a == entry)
                .ok_or("aggregate slot was not collected")?;
            CoreExpr::AggregateValue { slot: slot as u32 }
        }
        CoreExpr::Path {
            root: PathRoot::Alias(name),
            ..
        } => {
            return Err(format!(
                "post-aggregate alias `{name}` must be represented by a GROUP BY slot"
            ))
        }
        CoreExpr::Literal { .. }
        | CoreExpr::Path { .. }
        | CoreExpr::GroupKey { .. }
        | CoreExpr::AggregateValue { .. } => e.clone(),
        CoreExpr::Array { items } => CoreExpr::Array {
            items: items.iter().map(go).collect::<Result<_, _>>()?,
        },
        CoreExpr::Record { fields } => CoreExpr::Record {
            fields: fields
                .iter()
                .map(|f| {
                    Ok(RecordField {
                        name: f.name.clone(),
                        value: go(&f.value)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        },
        CoreExpr::Unary { op, expr } => CoreExpr::Unary {
            op: *op,
            expr: boxed(expr)?,
        },
        CoreExpr::Binary { op, left, right } => CoreExpr::Binary {
            op: *op,
            left: boxed(left)?,
            right: boxed(right)?,
        },
        CoreExpr::Quantifier {
            quantifier,
            variable,
            collection,
            predicate,
        } => CoreExpr::Quantifier {
            quantifier: *quantifier,
            variable: variable.clone(),
            collection: boxed(collection)?,
            predicate: boxed(predicate)?,
        },
        CoreExpr::Call { function, args } => CoreExpr::Call {
            function: function.clone(),
            args: args.iter().map(go).collect::<Result<_, _>>()?,
        },
    })
}

#[cfg(test)]
#[path = "query_tests.rs"]
mod tests;
