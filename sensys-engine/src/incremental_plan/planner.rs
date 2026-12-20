use super::ir::*;
use crate::incremental_algebra::{derive, ir as a};
use crate::logical_plan::ir::*;
use crate::optimizer::analysis::{analyze, Dependencies, PolicyAnalysis};
use crate::core_ir::ir::OrderDirectionIr;
use std::collections::BTreeMap;

pub(crate) fn build_incremental_plan(
    source: &LogicalProgramPlan,
) -> Result<IncrementalDataflowPlan, String> {
    let analysis = analyze(source)?;
    let mut policies = Vec::new();
    for (policy, facts) in source.bundle.policies.iter().zip(&analysis.policies) {
        policies.push(
            Builder::new(policy, facts)
                .build()
                .map_err(|e| format!("policy {}: {e}", policy.policy_id))?,
        );
    }
    Ok(IncrementalDataflowPlan {
        version: 1,
        source: source.clone(),
        policies,
    })
}

fn classify(d: &Dependencies) -> InputClass {
    match (d.history, d.event || d.environment) {
        (true, true) => InputClass::HistoryAndDecision,
        (true, false) => InputClass::HistoryOnly,
        (false, true) => InputClass::DecisionOnly,
        (false, false) if d.compile_time => InputClass::Constant,
        _ => InputClass::DecisionOnly,
    }
}

struct Builder<'a> {
    policy: &'a LogicalPolicyPlan,
    facts: &'a PolicyAnalysis,
    graph: a::Graph,
    functions: BTreeMap<String, ExpressionFunction>,
    nodes: Vec<NodeMapping>,
}

impl<'a> Builder<'a> {
    fn new(policy: &'a LogicalPolicyPlan, facts: &'a PolicyAnalysis) -> Self {
        Self {
            policy,
            facts,
            graph: a::Graph {
                nodes: vec![],
                roots: vec![],
            },
            functions: BTreeMap::new(),
            nodes: vec![],
        }
    }

    fn push(&mut self, op: a::Operator) -> a::NodeId {
        let id = a::NodeId(self.graph.nodes.len());
        self.graph.nodes.push(op);
        id
    }

    fn id(&self, node: PlanNodeId) -> a::NodeId {
        self.nodes[node.0 as usize].incremental
    }
    fn layout(&self, node: PlanNodeId) -> RowLayout {
        self.nodes[node.0 as usize].layout.clone()
    }

    fn function(
        &mut self,
        owner: PlanNodeId,
        role: &str,
        layout: RowLayout,
        body: FunctionBody,
        output: a::FunctionOutput,
    ) -> a::Function {
        // Node-local facts are a conservative upper bound for every expression
        // within that node; using a broader bound can defer work, never hide faults.
        let properties = self.facts.nodes[owner.0 as usize].local.clone();
        let bindings = properties
            .dependencies
            .bindings
            .iter()
            .map(|id| {
                let binding = self.policy.bindings.iter().find(|b| b.id == *id).unwrap();
                BindingRoot {
                    binding: *id,
                    name: binding.name.clone(),
                    root: self.id(binding.root),
                }
            })
            .collect::<Vec<_>>();
        let contract = a::Function {
            name: format!("n{}.{}", owner.0, role),
            input_width: layout.columns.len(),
            output,
            effect: if properties.may_error || properties.may_missing {
                a::Effect::MayFault
            } else {
                a::Effect::Total
            },
            // A history binding can change between snapshots even without a new
            // proposal. It is not a fixed function of the delta row alone.
            context_dependent: properties.dependencies.event
                || properties.dependencies.environment
                || !bindings.is_empty()
                || matches!(body, FunctionBody::Scope(_)),
        };
        self.functions.insert(
            contract.name.clone(),
            ExpressionFunction {
                contract: contract.clone(),
                layout,
                body,
                properties,
                bindings,
            },
        );
        contract
    }

    fn build(mut self) -> Result<IncrementalPolicyPlan, String> {
        for node in &self.policy.nodes {
            let (id, layout) = self
                .translate(node)
                .map_err(|e| format!("node {}: {e}", node.id.0))?;
            let facts = &self.facts.nodes[node.id.0 as usize];
            self.nodes.push(NodeMapping {
                logical: node.id,
                incremental: id,
                layout,
                input_class: classify(&facts.properties.dependencies),
                demand: facts.demand.clone(),
                evaluation: facts.evaluation.clone(),
                reason: String::new(),
            });
        }
        let bindings = self
            .policy
            .bindings
            .iter()
            .map(|b| BindingRoot {
                binding: b.id,
                name: b.name.clone(),
                root: self.id(b.root),
            })
            .collect::<Vec<_>>();
        self.graph.roots = bindings.iter().map(|b| b.root).collect();
        let program = derive(&self.graph)?;
        for node in &mut self.nodes {
            let formula = &program.formulas[node.incremental.0];
            node.reason = match formula.recipe {
                a::Recipe::Deferred if formula.may_fault => "Demand-time evaluation preserves possible missing/error visibility",
                a::Recipe::Deferred => "Proposal, environment, or lazy binding dependency is not a fixed delta-row function",
                a::Recipe::ScopedReplacement => "Re-evaluate membership at the requested decision frontier; no destructive expiration",
                a::Recipe::OrderedReplacement => "Ordered replacement specification; physical selection algorithm remains undecided",
                a::Recipe::GroupReplacement { .. } => "Per-group exact updates; output rows are replaced, not summed",
                a::Recipe::Equation(_) => "Total fixed function admits a relational delta equation",
                a::Recipe::DistinctReplacement => "Track multiplicity and representative changes",
                a::Recipe::SourceDelta => "Admitted completed/failed event source",
                a::Recipe::ValueReplacement => "Lazy materialized value replacement",
                a::Recipe::BindingRead => "Lazy read of an earlier relation-valued binding",
            }.into();
        }
        Ok(IncrementalPolicyPlan {
            policy_id: self.policy.policy_id.clone(),
            program,
            functions: self.functions,
            bindings,
            nodes: self.nodes,
        })
    }

    fn translate(&mut self, node: &PlanNode) -> Result<(a::NodeId, RowLayout), String> {
        use a::Operator as A;
        use LogicalOperator as L;
        let owner = node.id;
        let (op, layout) = match &node.operator {
            L::Scan {
                tool,
                status,
                alias,
                required_fields,
            } => {
                let layout = RowLayout {
                    columns: vec![Column::Alias {
                        name: alias.clone(),
                        source: owner,
                        identity: 0,
                        raw: true,
                    }],
                    identity_width: 1,
                };
                let scan = self.push(A::Scan {
                    stream: tool.clone(),
                    status: *status,
                    width: 1,
                });
                if let Some(fields) = required_fields {
                    let projection = self.function(
                        owner,
                        "scan_projection",
                        layout.clone(),
                        FunctionBody::ScanProjection {
                            required_fields: fields.clone(),
                        },
                        a::FunctionOutput::Tuple(1),
                    );
                    return Ok((
                        self.push(A::Project {
                            input: scan,
                            projection,
                        }),
                        layout,
                    ));
                }
                return Ok((scan, layout));
            }
            L::BindingRef {
                binding_root,
                alias,
                ..
            } => (
                A::BindingRef {
                    input: self.id(*binding_root),
                },
                RowLayout {
                    columns: vec![Column::Alias {
                        name: alias.clone(),
                        source: owner,
                        identity: 0,
                        raw: false,
                    }],
                    identity_width: 1,
                },
            ),
            L::TemporalFilter { input, scope } => {
                let layout = self.layout(*input);
                let predicate = self.function(
                    owner,
                    "scope",
                    layout.clone(),
                    FunctionBody::Scope(scope.clone()),
                    a::FunctionOutput::Predicate,
                );
                (
                    A::ScopedFilter {
                        input: self.id(*input),
                        predicate,
                    },
                    layout,
                )
            }
            L::Filter {
                input, predicate, ..
            } => {
                let layout = self.layout(*input);
                let predicate = self.function(
                    owner,
                    "predicate",
                    layout.clone(),
                    FunctionBody::Expressions(vec![predicate.clone()]),
                    a::FunctionOutput::Predicate,
                );
                (
                    A::Filter {
                        input: self.id(*input),
                        predicate,
                    },
                    layout,
                )
            }
            L::Join {
                left,
                right,
                predicate,
            } => {
                let mut layout = self.layout(*left);
                let mut right_layout = self.layout(*right);
                for column in &mut right_layout.columns {
                    if let Column::Alias { identity, .. } = column {
                        *identity += layout.identity_width;
                    }
                }
                layout.identity_width += right_layout.identity_width;
                layout.columns.extend(right_layout.columns);
                let predicate = self.function(
                    owner,
                    "join",
                    layout.clone(),
                    FunctionBody::Expressions(vec![predicate.clone()]),
                    a::FunctionOutput::Predicate,
                );
                (
                    A::Join {
                        left: self.id(*left),
                        right: self.id(*right),
                        predicate,
                    },
                    layout,
                )
            }
            L::Aggregate {
                input,
                group_keys,
                aggregates,
            } => {
                let layout = self.layout(*input);
                let keys = self.function(
                    owner,
                    "group_keys",
                    layout.clone(),
                    FunctionBody::GroupKeys(
                        group_keys.iter().map(|k| k.expression.clone()).collect(),
                    ),
                    a::FunctionOutput::Tuple(group_keys.len()),
                );
                let mut reductions = Vec::new();
                for entry in aggregates {
                    let argument = entry.argument.as_ref().map(|expr| {
                        self.function(
                            owner,
                            &format!("aggregate_{}", entry.slot.0),
                            layout.clone(),
                            FunctionBody::Expressions(vec![expr.clone()]),
                            a::FunctionOutput::Number,
                        )
                    });
                    reductions.push(a::Reduction {
                        function: entry.function,
                        argument,
                    });
                }
                let columns = group_keys
                    .iter()
                    .map(|g| Column::Group { slot: g.slot })
                    .chain(
                        aggregates
                            .iter()
                            .map(|g| Column::Aggregate { slot: g.slot }),
                    )
                    .collect();
                (
                    A::Aggregate {
                        input: self.id(*input),
                        keys,
                        reductions,
                    },
                    RowLayout {
                        columns,
                        identity_width: 0,
                    },
                )
            }
            L::Sort { input, keys } | L::TopK { input, keys, .. } => {
                let layout = self.layout(*input);
                let descending = keys
                    .iter()
                    .map(|k| k.direction == OrderDirectionIr::Desc)
                    .collect();
                let keys = self.function(
                    owner,
                    "sort_keys",
                    layout.clone(),
                    FunctionBody::SortKeys(keys.clone()),
                    a::FunctionOutput::Tuple(keys.len()),
                );
                let input = self.id(*input);
                let op = if let L::TopK { count, .. } = &node.operator {
                    A::TopK {
                        input,
                        keys,
                        descending,
                        count: *count,
                    }
                } else {
                    A::Sort {
                        input,
                        keys,
                        descending,
                    }
                };
                (op, layout)
            }
            L::Limit { input, count } => (
                A::Limit {
                    input: self.id(*input),
                    count: *count,
                },
                self.layout(*input),
            ),
            L::Project { input, expression } => {
                let layout = self.layout(*input);
                let projection = self.function(
                    owner,
                    "projection",
                    layout.clone(),
                    FunctionBody::Expressions(vec![expression.clone()]),
                    a::FunctionOutput::Tuple(1),
                );
                (
                    A::Project {
                        input: self.id(*input),
                        projection,
                    },
                    RowLayout {
                        columns: vec![Column::Projected],
                        identity_width: layout.identity_width,
                    },
                )
            }
            L::Distinct { input } => (
                A::Distinct {
                    input: self.id(*input),
                },
                self.layout(*input),
            ),
            L::Materialize { input, mode, .. } => {
                let mode = match mode {
                    MaterializeMode::Scalar => a::Mode::Scalar,
                    MaterializeMode::OptionalSingle => a::Mode::OptionalSingle,
                    MaterializeMode::Array => a::Mode::Array,
                };
                (
                    A::Materialize {
                        input: self.id(*input),
                        mode,
                    },
                    RowLayout::default(),
                )
            }
        };
        Ok((self.push(op), layout))
    }
}
