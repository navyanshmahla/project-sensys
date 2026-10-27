use super::ir::*;
use crate::policy_ir::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogicalPlanError {
    pub policy_id: Option<String>,
    pub binding: Option<String>,
    pub message: String,
}

impl LogicalPlanError {
    fn program(message: impl Into<String>) -> Self {
        Self {
            policy_id: None,
            binding: None,
            message: message.into(),
        }
    }
}

impl fmt::Display for LogicalPlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.policy_id, &self.binding) {
            (Some(policy), Some(binding)) => {
                write!(
                    f,
                    "policy `{policy}`, binding `{binding}`: {}",
                    self.message
                )
            }
            (Some(policy), None) => write!(f, "policy `{policy}`: {}", self.message),
            (None, _) => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for LogicalPlanError {}

pub(crate) fn build_logical_plan(
    program: &CompiledPolicyProgramIr,
) -> Result<LogicalProgramPlan, LogicalPlanError> {
    if program.ir_version != POLICY_IR_VERSION {
        return Err(LogicalPlanError::program(format!(
            "logical planning requires PolicyIR version {POLICY_IR_VERSION}, got {}",
            program.ir_version
        )));
    }

    let mut tool_names = BTreeSet::new();
    for tool in &program.tool_registry {
        if !tool_names.insert(tool.name.clone()) {
            return Err(LogicalPlanError::program(format!(
                "duplicate tool `{}` in PolicyIR",
                tool.name
            )));
        }
    }

    let mut policy_ids = BTreeSet::new();
    let mut policies = Vec::with_capacity(program.bundle.policies.len());
    for policy in &program.bundle.policies {
        if !policy_ids.insert(policy.policy_id.clone()) {
            return Err(LogicalPlanError::program(format!(
                "duplicate policy `{}` in PolicyIR",
                policy.policy_id
            )));
        }
        policies.push(PolicyPlanner::new(policy, &tool_names).build()?);
    }

    Ok(LogicalProgramPlan {
        plan_version: LOGICAL_PLAN_VERSION,
        source_ir_version: program.ir_version,
        catalog: LogicalCatalog {
            tools: program.tool_registry.clone(),
            environment: program.environment.clone(),
            agents: program.agents.clone(),
        },
        runtime: program.runtime.clone(),
        bundle: LogicalBundlePlan {
            policy_bundle_id: program.bundle.policy_bundle_id.clone(),
            version: program.bundle.version.clone(),
            environment_id: program.bundle.environment_id.clone(),
            policies,
        },
    })
}

#[derive(Clone)]
struct KnownBinding {
    id: BindingPlanId,
    root: PlanNodeId,
    result_type: TypeIr,
}

struct PolicyPlanner<'a> {
    policy: &'a PolicyRuleIr,
    tools: &'a BTreeSet<String>,
    nodes: Vec<PlanNode>,
    bindings: BTreeMap<String, KnownBinding>,
    current_binding: Option<String>,
}

impl<'a> PolicyPlanner<'a> {
    fn new(policy: &'a PolicyRuleIr, tools: &'a BTreeSet<String>) -> Self {
        Self {
            policy,
            tools,
            nodes: Vec::new(),
            bindings: BTreeMap::new(),
            current_binding: None,
        }
    }

    fn build(mut self) -> Result<LogicalPolicyPlan, LogicalPlanError> {
        if !self.tools.contains(&self.policy.trigger.tool) {
            return Err(self.error(format!(
                "trigger references unknown tool `{}`",
                self.policy.trigger.tool
            )));
        }
        for filter in &self.policy.trigger.filters {
            self.validate_expr(filter, &BTreeSet::new(), &mut BTreeSet::new(), false)?;
        }
        let trigger = TriggerPlan {
            tool: self.policy.trigger.tool.clone(),
            filters: self
                .policy
                .trigger
                .filters
                .iter()
                .map(lower_plain_expr)
                .collect::<Result<_, _>>()
                .map_err(|message| self.error(message))?,
        };

        let mut binding_plans = Vec::with_capacity(self.policy.bindings.len());
        for binding in &self.policy.bindings {
            self.current_binding = Some(binding.name.clone());
            if self.bindings.contains_key(&binding.name) {
                return Err(self.error(format!("duplicate binding `{}` in PolicyIR", binding.name)));
            }
            let root = self.plan_query(&binding.query, &binding.result_type)?;
            let id = BindingPlanId(to_u32(binding_plans.len(), "binding", &self)?);
            let known = KnownBinding {
                id,
                root,
                result_type: binding.result_type.clone(),
            };
            self.bindings.insert(binding.name.clone(), known);
            binding_plans.push(LogicalBindingPlan {
                id,
                name: binding.name.clone(),
                root,
                result_type: binding.result_type.clone(),
            });
        }
        self.current_binding = None;

        let requirements = self
            .policy
            .requirements
            .iter()
            .enumerate()
            .map(|(ordinal, expression)| {
                self.validate_expr(expression, &BTreeSet::new(), &mut BTreeSet::new(), false)?;
                Ok(RequirementPlan {
                    ordinal: to_u32(ordinal, "requirement", &self)?,
                    expression: lower_plain_expr(expression)
                        .map_err(|message| self.error(message))?,
                })
            })
            .collect::<Result<Vec<_>, LogicalPlanError>>()?;

        Ok(LogicalPolicyPlan {
            policy_id: self.policy.policy_id.clone(),
            description: self.policy.description.clone(),
            trigger,
            bindings: binding_plans,
            requirements,
            effects: LogicalEffects {
                on_pass: self.policy.effects.on_pass,
                on_fail: self.policy.effects.on_fail,
                on_missing: self.policy.effects.on_missing,
                on_error: self.policy.effects.on_error,
            },
            nodes: self.nodes,
        })
    }

    fn plan_query(
        &mut self,
        query: &QueryIr,
        result_type: &TypeIr,
    ) -> Result<PlanNodeId, LogicalPlanError> {
        self.validate_query_shape(query)?;
        self.validate_query_expressions(query)?;

        let raw_sources = usize::from(is_tool_source(&query.from.source))
            + query
                .joins
                .iter()
                .filter(|join| is_tool_source(&join.relation.source))
                .count();
        if query.temporal.is_some() && raw_sources == 0 {
            return Err(
                self.error("query-level temporal scope has no raw tool stream to constrain")
            );
        }

        let mut aliases = BTreeSet::new();
        let mut root = self.plan_relation(&query.from, query.temporal.as_ref())?;
        aliases.insert(query.from.alias.clone());

        for join in &query.joins {
            if !aliases.insert(join.relation.alias.clone()) {
                return Err(self.error(format!(
                    "duplicate relation alias `{}` in PolicyIR",
                    join.relation.alias
                )));
            }
            let right = self.plan_relation(&join.relation, query.temporal.as_ref())?;
            let predicate = lower_plain_expr(&join.on).map_err(|message| self.error(message))?;
            root = self.push(LogicalOperator::Join {
                left: root,
                right,
                predicate,
            })?;
        }

        for filter in &query.filters {
            let predicate = lower_plain_expr(filter).map_err(|message| self.error(message))?;
            root = self.push(LogicalOperator::Filter {
                input: root,
                phase: FilterPhase::Where,
                predicate,
            })?;
        }

        let group_keys = query
            .group_by
            .iter()
            .enumerate()
            .map(|(index, expression)| {
                Ok(LogicalGroupKey {
                    slot: GroupSlotId(to_u32(index, "group slot", self)?),
                    expression: lower_plain_expr(expression)
                        .map_err(|message| self.error(message))?,
                })
            })
            .collect::<Result<Vec<_>, LogicalPlanError>>()?;

        let mut aggregates = AggregateRegistry::default();
        aggregates
            .collect_from(&query.select.value)
            .map_err(|message| self.error(message))?;
        if let Some(having) = &query.having {
            aggregates
                .collect_from(having)
                .map_err(|message| self.error(message))?;
        }
        for order in &query.order_by {
            aggregates
                .collect_from(&order.expr)
                .map_err(|message| self.error(message))?;
        }

        let uses_aggregation = !group_keys.is_empty() || !aggregates.entries.is_empty();
        if uses_aggregation {
            root = self.push(LogicalOperator::Aggregate {
                input: root,
                group_keys: group_keys.clone(),
                aggregates: aggregates.logical_aggregates(),
            })?;
        }

        if let Some(having) = &query.having {
            if !uses_aggregation {
                return Err(self.error("HAVING requires grouping or aggregation"));
            }
            let predicate = lower_post_aggregate_expr(having, &query.group_by, &aggregates)
                .map_err(|message| self.error(message))?;
            root = self.push(LogicalOperator::Filter {
                input: root,
                phase: FilterPhase::Having,
                predicate,
            })?;
        }

        let mut sort_keys = Vec::new();
        for key in &query.order_by {
            let expression = if uses_aggregation {
                lower_post_aggregate_expr(&key.expr, &query.group_by, &aggregates)
            } else {
                lower_plain_expr(&key.expr)
            }
            .map_err(|message| self.error(message))?;
            sort_keys.push(LogicalSortKey {
                key: LogicalSortKeyKind::Expression { expression },
                direction: key.direction,
            });
        }
        if group_keys.is_empty() {
            if !uses_aggregation {
                sort_keys.extend(query.stable_tie_breakers.iter().map(|key| LogicalSortKey {
                    key: LogicalSortKeyKind::Stable {
                        alias: key.alias.clone(),
                        key: key.key,
                    },
                    direction: key.direction,
                }));
            }
        } else {
            for group in &group_keys {
                let key = LogicalSortKeyKind::Expression {
                    expression: LogicalExpr::GroupSlot { slot: group.slot },
                };
                if !sort_keys.iter().any(|existing| existing.key == key) {
                    sort_keys.push(LogicalSortKey {
                        key,
                        direction: OrderDirectionIr::Asc,
                    });
                }
            }
        }
        if !sort_keys.is_empty() {
            root = self.push(LogicalOperator::Sort {
                input: root,
                keys: sort_keys,
            })?;
        }

        if matches!(
            query.select.mode,
            SelectModeIr::Latest | SelectModeIr::First
        ) {
            root = self.push(LogicalOperator::Limit {
                input: root,
                count: 1,
            })?;
        }

        let selected = if uses_aggregation {
            lower_post_aggregate_expr(&query.select.value, &query.group_by, &aggregates)
        } else {
            lower_plain_expr(&query.select.value)
        }
        .map_err(|message| self.error(message))?;
        root = self.push(LogicalOperator::Project {
            input: root,
            expression: selected,
        })?;

        if query.select.mode == SelectModeIr::Distinct {
            root = self.push(LogicalOperator::Distinct { input: root })?;
        }

        let mode = match query.select.mode {
            SelectModeIr::Scalar => MaterializeMode::Scalar,
            SelectModeIr::Latest | SelectModeIr::First => MaterializeMode::OptionalSingle,
            SelectModeIr::All | SelectModeIr::Distinct => MaterializeMode::Array,
        };
        self.push(LogicalOperator::Materialize {
            input: root,
            mode,
            result_type: result_type.clone(),
        })
    }

    fn plan_relation(
        &mut self,
        relation: &RelationIr,
        query_default: Option<&TemporalScopeIr>,
    ) -> Result<PlanNodeId, LogicalPlanError> {
        let (mut root, effective_temporal) = match &relation.source {
            RelationSourceIr::ToolStream { tool, status } => {
                if !self.tools.contains(tool) {
                    return Err(self.error(format!("relation references unknown tool `{tool}`")));
                }
                let node = self.push(LogicalOperator::Scan {
                    tool: tool.clone(),
                    status: *status,
                    alias: relation.alias.clone(),
                    required_fields: None,
                })?;
                (node, relation.temporal.as_ref().or(query_default))
            }
            RelationSourceIr::Binding { name } => {
                if relation.temporal.is_some() {
                    return Err(self.error(format!(
                        "binding relation `{name}` cannot have a temporal scope"
                    )));
                }
                let known =
                    self.bindings.get(name).cloned().ok_or_else(|| {
                        self.error(format!("unknown or forward binding `{name}`"))
                    })?;
                if !matches!(known.result_type, TypeIr::Array { .. }) {
                    return Err(self.error(format!("binding `{name}` is not relation-valued")));
                }
                let node = self.push(LogicalOperator::BindingRef {
                    binding: known.id,
                    binding_name: name.clone(),
                    binding_root: known.root,
                    alias: relation.alias.clone(),
                })?;
                (node, None)
            }
        };

        if let Some(scope) = effective_temporal {
            root = self.push(LogicalOperator::TemporalFilter {
                input: root,
                scope: lower_temporal(scope).map_err(|message| self.error(message))?,
            })?;
        }
        Ok(root)
    }

    fn validate_query_shape(&self, query: &QueryIr) -> Result<(), LogicalPlanError> {
        let has_aggregate = contains_aggregate(&query.select.value)
            || query.having.as_ref().is_some_and(contains_aggregate)
            || query
                .order_by
                .iter()
                .any(|key| contains_aggregate(&key.expr));
        match query.select.mode {
            SelectModeIr::Scalar => {
                if !has_aggregate || !query.group_by.is_empty() {
                    return Err(
                        self.error("scalar SELECT requires a global aggregate without GROUP BY")
                    );
                }
            }
            SelectModeIr::Latest => {
                if !is_tool_source(&query.from.source)
                    || !query.group_by.is_empty()
                    || has_aggregate
                    || !query.order_by.is_empty()
                {
                    return Err(self.error(
                        "LATEST requires an ungrouped raw primary stream without explicit ordering",
                    ));
                }
            }
            SelectModeIr::First | SelectModeIr::All => {
                if has_aggregate && query.group_by.is_empty() {
                    return Err(self.error("a global aggregate requires scalar SELECT"));
                }
            }
            SelectModeIr::Distinct => {
                if has_aggregate || !query.group_by.is_empty() {
                    return Err(self.error("DISTINCT cannot be grouped or aggregated"));
                }
            }
        }

        if query.having.is_some() && !has_aggregate && query.group_by.is_empty() {
            return Err(self.error("HAVING requires grouping or aggregation"));
        }
        // Raw row identity is unavailable after aggregation. Group slots provide
        // the total order there; a global aggregate has only one row.
        let aggregated = has_aggregate || !query.group_by.is_empty();
        if !aggregated || !query.stable_tie_breakers.is_empty() {
            let direction = if query.select.mode == SelectModeIr::Latest {
                OrderDirectionIr::Desc
            } else {
                OrderDirectionIr::Asc
            };
            let mut expected = Vec::new();
            for relation in
                std::iter::once(&query.from).chain(query.joins.iter().map(|join| &join.relation))
            {
                match &relation.source {
                    RelationSourceIr::ToolStream { .. } => {
                        expected.push(StableOrderKeyIr {
                            alias: relation.alias.clone(),
                            key: StableKeyIr::Step,
                            direction,
                        });
                        expected.push(StableOrderKeyIr {
                            alias: relation.alias.clone(),
                            key: StableKeyIr::ToolCallId,
                            direction: OrderDirectionIr::Asc,
                        });
                    }
                    RelationSourceIr::Binding { .. } => expected.push(StableOrderKeyIr {
                        alias: relation.alias.clone(),
                        key: StableKeyIr::BindingPosition,
                        direction,
                    }),
                }
            }
            if query.stable_tie_breakers != expected {
                return Err(self.error("stable ordering keys must match relation identities, declaration order, and SELECT direction"));
            }
        }
        Ok(())
    }

    fn validate_query_expressions(&self, query: &QueryIr) -> Result<(), LogicalPlanError> {
        let mut aliases = BTreeSet::new();
        for relation in
            std::iter::once(&query.from).chain(query.joins.iter().map(|join| &join.relation))
        {
            if relation.alias == "event"
                || relation.alias == "env"
                || self.bindings.contains_key(&relation.alias)
            {
                return Err(self.error(format!(
                    "relation alias `{}` shadows an existing name",
                    relation.alias
                )));
            }
        }
        aliases.insert(query.from.alias.clone());
        for join in &query.joins {
            if !aliases.insert(join.relation.alias.clone()) {
                return Err(self.error(format!(
                    "duplicate relation alias `{}` in PolicyIR",
                    join.relation.alias
                )));
            }
            self.validate_expr(&join.on, &aliases, &mut BTreeSet::new(), false)?;
        }
        for expression in query.filters.iter().chain(&query.group_by) {
            self.validate_expr(expression, &aliases, &mut BTreeSet::new(), false)?;
        }
        for expression in std::iter::once(&query.select.value)
            .chain(query.having.iter())
            .chain(query.order_by.iter().map(|key| &key.expr))
        {
            self.validate_expr(expression, &aliases, &mut BTreeSet::new(), true)?;
        }
        Ok(())
    }

    // Validate planner-stage scope and aggregate structure, not schema types.
    fn validate_expr(
        &self,
        expression: &ExprIr,
        aliases: &BTreeSet<String>,
        variables: &mut BTreeSet<String>,
        allow_aggregate: bool,
    ) -> Result<(), LogicalPlanError> {
        match expression {
            ExprIr::Literal { .. } => {}
            ExprIr::Path { root, .. } => match root {
                PathRootIr::Event | PathRootIr::Environment => {}
                PathRootIr::Alias(name) => {
                    if !aliases.contains(name) {
                        return Err(self.error(format!("unknown or out-of-scope alias `{name}`")));
                    }
                }
                PathRootIr::Binding(name) => {
                    if !self.bindings.contains_key(name) {
                        return Err(self.error(format!("unknown or forward binding `{name}`")));
                    }
                }
                PathRootIr::Variable(name) => {
                    if !variables.contains(name) {
                        return Err(self.error(format!("unbound quantifier variable `{name}`")));
                    }
                }
            },
            ExprIr::Array { items } => {
                for item in items {
                    self.validate_expr(item, aliases, variables, allow_aggregate)?;
                }
            }
            ExprIr::Record { fields } => {
                for field in fields {
                    self.validate_expr(&field.value, aliases, variables, allow_aggregate)?;
                }
            }
            ExprIr::Unary { expr, .. } => {
                self.validate_expr(expr, aliases, variables, allow_aggregate)?;
            }
            ExprIr::Binary { left, right, .. } => {
                self.validate_expr(left, aliases, variables, allow_aggregate)?;
                self.validate_expr(right, aliases, variables, allow_aggregate)?;
            }
            ExprIr::Aggregate { function, argument } => {
                if !allow_aggregate {
                    return Err(self.error("aggregate used outside an aggregate query stage"));
                }
                match function {
                    AggregateIr::Count if argument.is_some() => {
                        return Err(self.error("COUNT takes no argument"));
                    }
                    AggregateIr::Sum | AggregateIr::Min | AggregateIr::Max
                        if argument.is_none() =>
                    {
                        return Err(self.error("SUM/MIN/MAX require an argument"));
                    }
                    AggregateIr::Count | AggregateIr::Sum | AggregateIr::Min | AggregateIr::Max => {
                    }
                }
                if let Some(argument) = argument {
                    if contains_aggregate(argument) {
                        return Err(self.error("nested aggregates are not supported"));
                    }
                    self.validate_expr(argument, aliases, variables, false)?;
                }
            }
            ExprIr::CollectionQuantifier {
                variable,
                collection,
                predicate,
                ..
            } => {
                self.validate_expr(collection, aliases, variables, allow_aggregate)?;
                if variable == "event"
                    || variable == "env"
                    || aliases.contains(variable)
                    || self.bindings.contains_key(variable)
                    || !variables.insert(variable.clone())
                {
                    return Err(self.error(format!(
                        "quantifier variable `{variable}` shadows an existing name"
                    )));
                }
                self.validate_expr(predicate, aliases, variables, false)?;
                variables.remove(variable);
            }
        }
        Ok(())
    }

    fn push(&mut self, operator: LogicalOperator) -> Result<PlanNodeId, LogicalPlanError> {
        let id = PlanNodeId(to_u32(self.nodes.len(), "plan node", self)?);
        self.nodes.push(PlanNode { id, operator });
        Ok(id)
    }

    fn error(&self, message: impl Into<String>) -> LogicalPlanError {
        LogicalPlanError {
            policy_id: Some(self.policy.policy_id.clone()),
            binding: self.current_binding.clone(),
            message: message.into(),
        }
    }
}

fn to_u32(
    value: usize,
    subject: &str,
    planner: &PolicyPlanner<'_>,
) -> Result<u32, LogicalPlanError> {
    u32::try_from(value).map_err(|_| planner.error(format!("too many {subject}s")))
}

fn is_tool_source(source: &RelationSourceIr) -> bool {
    match source {
        RelationSourceIr::ToolStream { .. } => true,
        RelationSourceIr::Binding { .. } => false,
    }
}

fn lower_temporal(scope: &TemporalScopeIr) -> Result<LogicalTemporalScope, String> {
    match scope {
        TemporalScopeIr::Before { anchor } => {
            if !is_event_step(anchor) {
                return Err("BEFORE anchor must be exactly `event.step`".into());
            }
            Ok(LogicalTemporalScope::Before {
                anchor: lower_plain_expr(anchor)?,
            })
        }
        TemporalScopeIr::WithinSteps { steps } => {
            Ok(LogicalTemporalScope::WithinSteps { steps: *steps })
        }
        TemporalScopeIr::WithinDuration { nanoseconds } => {
            Ok(LogicalTemporalScope::WithinDuration {
                nanoseconds: nanoseconds.clone(),
            })
        }
    }
}

fn is_event_step(expression: &ExprIr) -> bool {
    matches!(
        expression,
        ExprIr::Path {
            root: PathRootIr::Event,
            segments
        } if segments.as_slice() == ["step"]
    )
}

fn contains_aggregate(expression: &ExprIr) -> bool {
    match expression {
        ExprIr::Aggregate { .. } => true,
        ExprIr::Array { items } => items.iter().any(contains_aggregate),
        ExprIr::Record { fields } => fields.iter().any(|field| contains_aggregate(&field.value)),
        ExprIr::Unary { expr, .. } => contains_aggregate(expr),
        ExprIr::Binary { left, right, .. } => contains_aggregate(left) || contains_aggregate(right),
        ExprIr::CollectionQuantifier {
            collection,
            predicate,
            ..
        } => contains_aggregate(collection) || contains_aggregate(predicate),
        ExprIr::Literal { .. } | ExprIr::Path { .. } => false,
    }
}

fn lower_plain_expr(expression: &ExprIr) -> Result<LogicalExpr, String> {
    match expression {
        ExprIr::Literal { value } => Ok(LogicalExpr::Literal {
            value: value.clone(),
        }),
        ExprIr::Path { root, segments } => Ok(LogicalExpr::Path {
            root: root.clone(),
            segments: segments.clone(),
        }),
        ExprIr::Array { items } => Ok(LogicalExpr::Array {
            items: items
                .iter()
                .map(lower_plain_expr)
                .collect::<Result<_, _>>()?,
        }),
        ExprIr::Record { fields } => Ok(LogicalExpr::Record {
            fields: fields
                .iter()
                .map(|field| {
                    Ok(LogicalRecordField {
                        name: field.name.clone(),
                        value: lower_plain_expr(&field.value)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        }),
        ExprIr::Unary { op, expr } => Ok(LogicalExpr::Unary {
            op: *op,
            expression: Box::new(lower_plain_expr(expr)?),
        }),
        ExprIr::Binary { op, left, right } => Ok(LogicalExpr::Binary {
            op: *op,
            left: Box::new(lower_plain_expr(left)?),
            right: Box::new(lower_plain_expr(right)?),
        }),
        ExprIr::Aggregate { .. } => Err("aggregate used outside an aggregate query stage".into()),
        ExprIr::CollectionQuantifier {
            quantifier,
            variable,
            collection,
            predicate,
        } => Ok(LogicalExpr::CollectionQuantifier {
            quantifier: *quantifier,
            variable: variable.clone(),
            collection: Box::new(lower_plain_expr(collection)?),
            predicate: Box::new(lower_plain_expr(predicate)?),
        }),
    }
}

#[derive(Default)]
struct AggregateRegistry {
    entries: Vec<AggregateEntry>,
}

struct AggregateEntry {
    slot: AggregateSlotId,
    function: AggregateIr,
    argument: Option<ExprIr>,
    logical_argument: Option<LogicalExpr>,
}

impl AggregateRegistry {
    fn collect_from(&mut self, expression: &ExprIr) -> Result<(), String> {
        match expression {
            ExprIr::Aggregate { function, argument } => {
                if argument.as_deref().is_some_and(contains_aggregate) {
                    return Err("nested aggregates are not supported".into());
                }
                if self.entries.iter().any(|entry| {
                    entry.function == *function && entry.argument.as_ref() == argument.as_deref()
                }) {
                    return Ok(());
                }
                let logical_argument = argument.as_deref().map(lower_plain_expr).transpose()?;
                let slot = u32::try_from(self.entries.len())
                    .map(AggregateSlotId)
                    .map_err(|_| "too many aggregate slots")?;
                self.entries.push(AggregateEntry {
                    slot,
                    function: *function,
                    argument: argument.as_deref().cloned(),
                    logical_argument,
                });
            }
            ExprIr::Array { items } => {
                for item in items {
                    self.collect_from(item)?;
                }
            }
            ExprIr::Record { fields } => {
                for field in fields {
                    self.collect_from(&field.value)?;
                }
            }
            ExprIr::Unary { expr, .. } => self.collect_from(expr)?,
            ExprIr::Binary { left, right, .. } => {
                self.collect_from(left)?;
                self.collect_from(right)?;
            }
            ExprIr::CollectionQuantifier {
                collection,
                predicate,
                ..
            } => {
                self.collect_from(collection)?;
                self.collect_from(predicate)?;
            }
            ExprIr::Literal { .. } | ExprIr::Path { .. } => {}
        }
        Ok(())
    }

    fn slot_for(
        &self,
        function: AggregateIr,
        argument: Option<&ExprIr>,
    ) -> Option<AggregateSlotId> {
        self.entries
            .iter()
            .find(|entry| entry.function == function && entry.argument.as_ref() == argument)
            .map(|entry| entry.slot)
    }

    fn logical_aggregates(&self) -> Vec<LogicalAggregate> {
        self.entries
            .iter()
            .map(|entry| LogicalAggregate {
                slot: entry.slot,
                function: entry.function,
                argument: entry.logical_argument.clone(),
            })
            .collect()
    }
}

fn lower_post_aggregate_expr(
    expression: &ExprIr,
    group_keys: &[ExprIr],
    aggregates: &AggregateRegistry,
) -> Result<LogicalExpr, String> {
    if let Some(index) = group_keys.iter().position(|group| group == expression) {
        let slot = u32::try_from(index).map_err(|_| "too many group slots")?;
        return Ok(LogicalExpr::GroupSlot {
            slot: GroupSlotId(slot),
        });
    }

    match expression {
        ExprIr::Aggregate { function, argument } => aggregates
            .slot_for(*function, argument.as_deref())
            .map(|slot| LogicalExpr::AggregateSlot { slot })
            .ok_or_else(|| "aggregate slot was not collected".into()),
        ExprIr::Literal { value } => Ok(LogicalExpr::Literal {
            value: value.clone(),
        }),
        ExprIr::Path {
            root: PathRootIr::Alias(name),
            ..
        } => Err(format!(
            "post-aggregate alias `{name}` must be represented by a GROUP BY slot"
        )),
        ExprIr::Path { root, segments } => Ok(LogicalExpr::Path {
            root: root.clone(),
            segments: segments.clone(),
        }),
        ExprIr::Array { items } => Ok(LogicalExpr::Array {
            items: items
                .iter()
                .map(|item| lower_post_aggregate_expr(item, group_keys, aggregates))
                .collect::<Result<_, _>>()?,
        }),
        ExprIr::Record { fields } => Ok(LogicalExpr::Record {
            fields: fields
                .iter()
                .map(|field| {
                    Ok(LogicalRecordField {
                        name: field.name.clone(),
                        value: lower_post_aggregate_expr(&field.value, group_keys, aggregates)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        }),
        ExprIr::Unary { op, expr } => Ok(LogicalExpr::Unary {
            op: *op,
            expression: Box::new(lower_post_aggregate_expr(expr, group_keys, aggregates)?),
        }),
        ExprIr::Binary { op, left, right } => Ok(LogicalExpr::Binary {
            op: *op,
            left: Box::new(lower_post_aggregate_expr(left, group_keys, aggregates)?),
            right: Box::new(lower_post_aggregate_expr(right, group_keys, aggregates)?),
        }),
        ExprIr::CollectionQuantifier {
            quantifier,
            variable,
            collection,
            predicate,
        } => Ok(LogicalExpr::CollectionQuantifier {
            quantifier: *quantifier,
            variable: variable.clone(),
            collection: Box::new(lower_post_aggregate_expr(
                collection, group_keys, aggregates,
            )?),
            predicate: Box::new(lower_post_aggregate_expr(
                predicate, group_keys, aggregates,
            )?),
        }),
    }
}
