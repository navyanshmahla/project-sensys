//! Validation and conservative facts for the internal logical DAG.
//!
//! Demand describes values a consumer uses, not permission to skip evaluation.
//! In particular, a limit must not hide errors in an upstream eager operator.
//! Totality assumes catalog-validated inputs and an admitted history (unique
//! event IDs). Optional and unknown schema paths do not receive that guarantee.
use crate::logical_plan::ir::*;
use crate::core_ir::ir::types::*;
use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ProgramAnalysis {
    pub policies: Vec<PolicyAnalysis>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PolicyAnalysis {
    pub policy_id: String,
    /// Indexed by PlanNodeId, just like the validated logical plan.
    pub nodes: Vec<NodeAnalysis>,
    pub trigger: Vec<ExpressionProperties>,
    pub requirements: Vec<ExpressionProperties>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct NodeAnalysis {
    pub id: PlanNodeId,
    pub properties: NodeProperties,
    /// Operator-local expressions, separate from cumulative input dependencies.
    pub local: ExpressionProperties,
    /// Ordered mandatory conjuncts; splitting records facts, never reorders execution.
    pub conjuncts: Vec<PredicateAnalysis>,
    pub demand: ConsumerDemand,
    pub evaluation: EvaluationObligations,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PredicateAnalysis {
    pub expression: LogicalExpr,
    pub properties: ExpressionProperties,
}

impl NodeAnalysis {
    pub(crate) fn is_total(&self) -> bool {
        self.properties.is_total()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Dependencies {
    /// True exactly when no runtime input is needed.
    pub compile_time: bool,
    pub environment: bool,
    pub history: bool,
    pub event: bool,
    pub bindings: BTreeSet<BindingPlanId>,
}

impl Dependencies {
    fn constant() -> Self {
        Self {
            compile_time: true,
            ..Self::default()
        }
    }

    fn union(&mut self, other: &Self) {
        self.environment |= other.environment;
        self.history |= other.history;
        self.event |= other.event;
        self.bindings.extend(other.bindings.iter().copied());
        self.compile_time =
            !(self.environment || self.history || self.event || !self.bindings.is_empty());
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub(crate) enum FieldSource {
    Event,
    Environment,
    /// The scan or BindingRef introducing an alias, not the alias spelling.
    Node(PlanNodeId),
    Binding(BindingPlanId),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct RequiredField {
    pub source: FieldSource,
    /// An empty path means the entire value, including every nested field.
    pub path: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(crate) enum UniqueKey {
    Field(RequiredField),
    GroupSlot(GroupSlotId),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExpressionProperties {
    pub may_missing: bool,
    pub may_error: bool,
    pub dependencies: Dependencies,
    pub required_fields: BTreeSet<RequiredField>,
}

impl ExpressionProperties {
    fn constant() -> Self {
        Self {
            may_missing: false,
            may_error: false,
            dependencies: Dependencies::constant(),
            required_fields: BTreeSet::new(),
        }
    }

    fn union(&mut self, other: &Self) {
        self.may_missing |= other.may_missing;
        self.may_error |= other.may_error;
        self.dependencies.union(&other.dependencies);
        self.required_fields
            .extend(other.required_fields.iter().cloned());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "maximum", rename_all = "snake_case")]
pub(crate) enum CardinalityBound {
    Known(u64),
    Unknown,
}

impl CardinalityBound {
    fn cap(self, count: u64) -> Self {
        match self {
            Self::Known(n) => Self::Known(n.min(count)),
            Self::Unknown => Self::Known(count),
        }
    }

    fn product(self, other: Self) -> Self {
        match (self, other) {
            (Self::Known(0), _) | (_, Self::Known(0)) => Self::Known(0),
            (Self::Known(a), Self::Known(b)) => {
                a.checked_mul(b).map(Self::Known).unwrap_or(Self::Unknown)
            }
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "keys", rename_all = "snake_case")]
pub(crate) enum OrderingProperty {
    Unknown,
    Explicit(Vec<LogicalSortKey>),
    /// Selection preserves the sequence, but its old key expressions are out of scope.
    Preserved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TemporalBoundedness {
    NoHistory,
    Bounded,
    Unbounded,
}

impl TemporalBoundedness {
    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unbounded, _) | (_, Self::Unbounded) => Self::Unbounded,
            (Self::Bounded, _) | (_, Self::Bounded) => Self::Bounded,
            _ => Self::NoHistory,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct NodeProperties {
    pub may_missing: bool,
    pub may_error: bool,
    pub dependencies: Dependencies,
    pub required_fields: BTreeSet<RequiredField>,
    /// Relational rows before materialization, not the length of a scalar value.
    pub cardinality: CardinalityBound,
    pub ordering: OrderingProperty,
    /// Each entry is a proven unique tuple. No entries means unknown; an empty
    /// tuple proves at most one row. Keys must remain addressable in this stage.
    pub uniqueness: Vec<Vec<UniqueKey>>,
    /// Bounds history inspected, not the size of the output.
    pub temporal: TemporalBoundedness,
}

impl NodeProperties {
    pub(crate) fn is_total(&self) -> bool {
        !self.may_missing && !self.may_error
    }

    fn empty() -> Self {
        Self {
            may_missing: false,
            may_error: false,
            dependencies: Dependencies::constant(),
            required_fields: BTreeSet::new(),
            cardinality: CardinalityBound::Unknown,
            ordering: OrderingProperty::Unknown,
            uniqueness: Vec::new(),
            temporal: TemporalBoundedness::NoHistory,
        }
    }

    fn expression(&self) -> ExpressionProperties {
        ExpressionProperties {
            may_missing: self.may_missing,
            may_error: self.may_error,
            dependencies: self.dependencies.clone(),
            required_fields: self.required_fields.clone(),
        }
    }

    fn include(&mut self, expression: &ExpressionProperties) {
        self.may_missing |= expression.may_missing;
        self.may_error |= expression.may_error;
        self.dependencies.union(&expression.dependencies);
        self.required_fields
            .extend(expression.required_fields.iter().cloned());
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "count", rename_all = "snake_case")]
pub(crate) enum RowDemand {
    #[default]
    None,
    Prefix(u64),
    All,
}

impl RowDemand {
    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::All, _) | (_, Self::All) => Self::All,
            (Self::Prefix(a), Self::Prefix(b)) => Self::Prefix(a.max(b)),
            (Self::None, value) | (value, Self::None) => value,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ConsumerDemand {
    pub rows: RowDemand,
    pub values: bool,
    pub ordering: bool,
    pub required_fields: BTreeSet<RequiredField>,
}

impl ConsumerDemand {
    fn all() -> Self {
        Self {
            rows: RowDemand::All,
            values: true,
            ordering: true,
            ..Self::default()
        }
    }

    fn union(&mut self, other: &Self) {
        self.rows = self.rows.union(other.rows);
        self.values |= other.values;
        self.ordering |= other.ordering;
        self.required_fields
            .extend(other.required_fields.iter().cloned());
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct EvaluationObligations {
    pub required: bool,
    /// Conservative eager obligation; independent of the output prefix demanded.
    pub all_input_rows: bool,
    pub preserve_missing: bool,
    pub preserve_errors: bool,
    pub required_fields: BTreeSet<RequiredField>,
}

#[derive(Clone)]
struct Alias {
    source: PlanNodeId,
    ty: TypeIr,
    raw: bool,
}

#[derive(Clone, Default)]
struct Scope {
    aliases: BTreeMap<String, Alias>,
    groups: BTreeMap<GroupSlotId, ExpressionProperties>,
    aggregates: BTreeMap<AggregateSlotId, ExpressionProperties>,
    variables: BTreeMap<String, TypeIr>,
    grouped: bool,
    projected: bool,
    projected_type: Option<TypeIr>,
    materialized: bool,
}

struct Context<'a> {
    plan: &'a LogicalProgramPlan,
    policy: &'a LogicalPolicyPlan,
    bindings: BTreeMap<String, &'a LogicalBindingPlan>,
}

/// Validate every node, including unused nodes, before returning any analysis.
pub(crate) fn analyze(plan: &LogicalProgramPlan) -> Result<ProgramAnalysis, String> {
    if plan.plan_version != LOGICAL_PLAN_VERSION || plan.source_ir_version != crate::core_ir::ir::CORE_IR_VERSION {
        return Err("unsupported logical plan or source IR version".into());
    }
    unique_names(plan.catalog.tools.iter().map(|t| t.name.as_str()), "tool")?;
    unique_names(plan.catalog.agents.iter().map(String::as_str), "agent")?;
    unique_names(
        plan.bundle.policies.iter().map(|p| p.policy_id.as_str()),
        "policy",
    )?;
    for tool in &plan.catalog.tools {
        validate_fields(&tool.args)?;
        validate_fields(&tool.result)?;
    }
    if let Some(env) = &plan.catalog.environment {
        validate_fields(&env.fields)?;
    }
    let policies = plan
        .bundle
        .policies
        .iter()
        .map(|policy| {
            analyze_policy(plan, policy)
                .map_err(|error| format!("policy `{}`: {error}", policy.policy_id))
        })
        .collect::<Result<_, _>>()?;
    Ok(ProgramAnalysis { policies })
}

fn unique_names<'a>(names: impl Iterator<Item = &'a str>, subject: &str) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for name in names {
        if name.trim().is_empty() || !seen.insert(name) {
            return Err(format!("empty or duplicate {subject} name `{name}`"));
        }
    }
    Ok(())
}

fn validate_fields(fields: &[FieldSchemaIr]) -> Result<(), String> {
    unique_names(fields.iter().map(|f| f.name.as_str()), "field")?;
    for field in fields {
        validate_type(&field.ty)?;
    }
    Ok(())
}

fn validate_type(ty: &TypeIr) -> Result<(), String> {
    match ty {
        TypeIr::Object { fields } => validate_fields(fields),
        TypeIr::Array { items } | TypeIr::Optional { inner: items } => validate_type(items),
        TypeIr::String
        | TypeIr::Number
        | TypeIr::Boolean
        | TypeIr::Timestamp
        | TypeIr::Duration
        | TypeIr::Null
        | TypeIr::Any => Ok(()),
    }
}

fn base_type(ty: &TypeIr) -> &TypeIr {
    match ty {
        TypeIr::Optional { inner } => base_type(inner),
        _ => ty,
    }
}

fn field(name: &str, ty: TypeIr) -> FieldSchemaIr {
    FieldSchemaIr {
        name: name.into(),
        ty,
        optional: false,
        default: None,
    }
}

fn event_type(tool: &ToolSchemaIr, status: Option<HistoricalStatusIr>) -> TypeIr {
    let mut fields = vec![
        field("tool_call_id", TypeIr::String),
        field("step", TypeIr::Number),
        field("tool", TypeIr::String),
        field("status", TypeIr::String),
        field(
            "args",
            TypeIr::Object {
                fields: tool.args.clone(),
            },
        ),
        field(
            "metadata",
            TypeIr::Object {
                fields: vec![
                    field("agent_id", TypeIr::String),
                    field("run_id", TypeIr::String),
                    field("timestamp", TypeIr::Timestamp),
                ],
            },
        ),
    ];
    match status {
        Some(HistoricalStatusIr::Completed) => fields.push(field(
            "result",
            TypeIr::Object {
                fields: tool.result.clone(),
            },
        )),
        Some(HistoricalStatusIr::Failed) => fields.push(field("error", TypeIr::Any)),
        None => {}
    }
    TypeIr::Object { fields }
}

fn path_type(mut ty: &TypeIr, segments: &[String]) -> Result<TypeIr, String> {
    let mut optional = matches!(ty, TypeIr::Optional { .. });
    for segment in segments {
        if segment.is_empty() {
            return Err("empty path segment".into());
        }
        ty = match base_type(ty) {
            TypeIr::Object { fields } => {
                let field = fields
                    .iter()
                    .find(|f| f.name == *segment)
                    .ok_or_else(|| format!("unknown field `{segment}`"))?;
                optional |= field.optional || matches!(field.ty, TypeIr::Optional { .. });
                &field.ty
            }
            TypeIr::Any => return Ok(TypeIr::Any),
            _ => return Err(format!("field `{segment}` on a non-object value")),
        };
    }
    Ok(if optional {
        TypeIr::Optional {
            inner: Box::new(base_type(ty).clone()),
        }
    } else {
        ty.clone()
    })
}

impl Context<'_> {
    fn tool(&self, name: &str) -> Result<&ToolSchemaIr, String> {
        self.plan
            .catalog
            .tools
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| format!("unknown tool `{name}`"))
    }

    fn binding(&self, name: &str, before: usize) -> Result<&LogicalBindingPlan, String> {
        let binding = self
            .bindings
            .get(name)
            .ok_or_else(|| format!("unknown binding `{name}`"))?;
        if binding.root.0 as usize >= before {
            return Err(format!("forward or self binding reference `{name}`"));
        }
        Ok(binding)
    }

    fn expr(
        &self,
        expr: &LogicalExpr,
        scope: &Scope,
        before: usize,
        nodes: &[NodeAnalysis],
    ) -> Result<(ExpressionProperties, TypeIr), String> {
        let mut props = ExpressionProperties::constant();
        let ty = match expr {
            LogicalExpr::Literal { value } => match value {
                LiteralIr::String(_) => TypeIr::String,
                LiteralIr::Boolean(_) => TypeIr::Boolean,
                LiteralIr::Null => TypeIr::Null,
                LiteralIr::Number(number) => {
                    integer(&number.numerator)?;
                    if integer(&number.denominator)? <= BigInt::zero() {
                        return Err("number denominator must be positive".into());
                    }
                    TypeIr::Number
                }
                LiteralIr::Duration { nanoseconds } => {
                    integer(nanoseconds)?;
                    TypeIr::Duration
                }
            },
            LogicalExpr::Path { root, segments } => {
                if segments.iter().any(String::is_empty) {
                    return Err("empty path segment".into());
                }
                let (source, root_type) = match root {
                    PathRootIr::Event => {
                        props.dependencies.event = true;
                        (
                            Some(FieldSource::Event),
                            event_type(self.tool(&self.policy.trigger.tool)?, None),
                        )
                    }
                    PathRootIr::Environment => {
                        props.dependencies.environment = true;
                        (
                            Some(FieldSource::Environment),
                            TypeIr::Object {
                                fields: self
                                    .plan
                                    .catalog
                                    .environment
                                    .as_ref()
                                    .map(|e| e.fields.clone())
                                    .unwrap_or_default(),
                            },
                        )
                    }
                    PathRootIr::Alias(name) => {
                        let alias = scope
                            .aliases
                            .get(name)
                            .ok_or_else(|| format!("alias `{name}` is out of scope"))?;
                        props.union(&nodes[alias.source.0 as usize].properties.expression());
                        (Some(FieldSource::Node(alias.source)), alias.ty.clone())
                    }
                    PathRootIr::Binding(name) => {
                        let binding = self.binding(name, before)?;
                        props.union(&nodes[binding.root.0 as usize].properties.expression());
                        props.dependencies.bindings.insert(binding.id);
                        (
                            Some(FieldSource::Binding(binding.id)),
                            binding.result_type.clone(),
                        )
                    }
                    PathRootIr::Variable(name) => (
                        None,
                        scope
                            .variables
                            .get(name)
                            .cloned()
                            .ok_or_else(|| format!("variable `{name}` is out of scope"))?,
                    ),
                };
                let ty = path_type(&root_type, segments)?;
                if let Some(source) = source {
                    props.required_fields.insert(RequiredField {
                        source,
                        path: segments.clone(),
                    });
                }
                // Validated catalog inputs make required typed paths total. Unknown
                // shapes and optional ancestors are never promoted to that guarantee.
                props.may_missing |=
                    matches!(ty, TypeIr::Optional { .. }) || matches!(base_type(&ty), TypeIr::Any);
                props.may_error |= matches!(base_type(&ty), TypeIr::Any);
                props.dependencies.union(&Dependencies::constant());
                ty
            }
            LogicalExpr::Array { items } => {
                for item in items {
                    props.union(&self.expr(item, scope, before, nodes)?.0);
                }
                TypeIr::Array {
                    items: Box::new(TypeIr::Any),
                }
            }
            LogicalExpr::Record { fields } => {
                unique_names(fields.iter().map(|f| f.name.as_str()), "record field")?;
                let mut types = Vec::new();
                for f in fields {
                    let (p, ty) = self.expr(&f.value, scope, before, nodes)?;
                    props.union(&p);
                    types.push(field(&f.name, ty));
                }
                TypeIr::Object { fields: types }
            }
            LogicalExpr::Unary { op, expression } => {
                let (p, operand_type) = self.expr(expression, scope, before, nodes)?;
                props.union(&p);
                match op {
                    UnaryOpIr::Exists | UnaryOpIr::NotExists => {
                        // EXISTS handles absent values, not faults raised while
                        // evaluating its operand (including a lazy binding).
                        let absence_only = match expression.as_ref() {
                            LogicalExpr::Path {
                                root:
                                    PathRootIr::Event
                                    | PathRootIr::Environment
                                    | PathRootIr::Variable(_),
                                ..
                            } => true,
                            LogicalExpr::Path {
                                root: PathRootIr::Alias(name),
                                ..
                            } => {
                                !nodes[scope.aliases[name].source.0 as usize]
                                    .properties
                                    .may_missing
                            }
                            _ => false,
                        };
                        if absence_only {
                            props.may_missing = false;
                        }
                        TypeIr::Boolean
                    }
                    UnaryOpIr::Not => {
                        props.may_error |= !matches!(base_type(&operand_type), TypeIr::Boolean);
                        TypeIr::Boolean
                    }
                    UnaryOpIr::Negate | UnaryOpIr::Positive => {
                        props.may_error |= !matches!(base_type(&operand_type), TypeIr::Number);
                        operand_type
                    }
                }
            }
            LogicalExpr::Binary { op, left, right } => {
                let (lp, lt) = self.expr(left, scope, before, nodes)?;
                let (rp, rt) = self.expr(right, scope, before, nodes)?;
                props.union(&lp);
                props.union(&rp);
                props.may_error |= !binary_total(*op, &lt, &rt, right);
                match op {
                    BinaryOpIr::Add
                    | BinaryOpIr::Subtract
                    | BinaryOpIr::Multiply
                    | BinaryOpIr::Divide => {
                        if matches!(
                            (base_type(&lt), base_type(&rt)),
                            (TypeIr::Number, TypeIr::Number)
                        ) {
                            TypeIr::Number
                        } else {
                            TypeIr::Any
                        }
                    }
                    BinaryOpIr::Eq
                    | BinaryOpIr::Neq
                    | BinaryOpIr::Gt
                    | BinaryOpIr::Gte
                    | BinaryOpIr::Lt
                    | BinaryOpIr::Lte
                    | BinaryOpIr::And
                    | BinaryOpIr::Or
                    | BinaryOpIr::In
                    | BinaryOpIr::NotIn => TypeIr::Boolean,
                }
            }
            LogicalExpr::GroupSlot { slot } => {
                props.union(
                    scope
                        .groups
                        .get(slot)
                        .ok_or_else(|| format!("group slot {} is out of scope", slot.0))?,
                );
                TypeIr::Any
            }
            LogicalExpr::AggregateSlot { slot } => {
                props.union(
                    scope
                        .aggregates
                        .get(slot)
                        .ok_or_else(|| format!("aggregate slot {} is out of scope", slot.0))?,
                );
                TypeIr::Any
            }
            LogicalExpr::CollectionQuantifier {
                variable,
                collection,
                predicate,
                ..
            } => {
                validate_local_name(variable)?;
                if scope.variables.contains_key(variable)
                    || scope.aliases.contains_key(variable)
                    || self
                        .bindings
                        .get(variable)
                        .is_some_and(|b| (b.root.0 as usize) < before)
                {
                    return Err(format!(
                        "quantifier variable `{variable}` shadows an existing name"
                    ));
                }
                // The new variable is deliberately absent from the collection's scope.
                let (p, ty) = self.expr(collection, scope, before, nodes)?;
                props.union(&p);
                let mut inner = scope.clone();
                let item = match base_type(&ty) {
                    TypeIr::Array { items } => (**items).clone(),
                    TypeIr::Any => TypeIr::Any,
                    _ => return Err("quantifier collection is not an array".into()),
                };
                inner.variables.insert(variable.clone(), item);
                let (predicate_props, predicate_type) =
                    self.expr(predicate, &inner, before, nodes)?;
                props.union(&predicate_props);
                props.may_error |= !matches!(base_type(&ty), TypeIr::Array { .. })
                    || !matches!(base_type(&predicate_type), TypeIr::Boolean);
                TypeIr::Boolean
            }
        };
        Ok((props, ty))
    }
}

fn integer(value: &str) -> Result<BigInt, String> {
    value
        .parse()
        .map_err(|_| format!("invalid integer `{value}`"))
}

fn primitive(ty: &TypeIr) -> bool {
    matches!(
        base_type(ty),
        TypeIr::String
            | TypeIr::Number
            | TypeIr::Boolean
            | TypeIr::Timestamp
            | TypeIr::Duration
            | TypeIr::Null
    )
}

fn ordered_primitive(ty: &TypeIr) -> bool {
    matches!(
        base_type(ty),
        TypeIr::String | TypeIr::Number | TypeIr::Timestamp | TypeIr::Duration
    )
}

fn binary_total(op: BinaryOpIr, left: &TypeIr, right: &TypeIr, rhs: &LogicalExpr) -> bool {
    let (left, right) = (base_type(left), base_type(right));
    match op {
        BinaryOpIr::Eq | BinaryOpIr::Neq => {
            primitive(left)
                && primitive(right)
                && (left == right || matches!(left, TypeIr::Null) || matches!(right, TypeIr::Null))
        }
        BinaryOpIr::Gt | BinaryOpIr::Gte | BinaryOpIr::Lt | BinaryOpIr::Lte => {
            left == right && ordered_primitive(left)
        }
        BinaryOpIr::And | BinaryOpIr::Or => {
            matches!((left, right), (TypeIr::Boolean, TypeIr::Boolean))
        }
        BinaryOpIr::Add | BinaryOpIr::Subtract | BinaryOpIr::Multiply => {
            matches!((left, right), (TypeIr::Number, TypeIr::Number))
        }
        BinaryOpIr::Divide => {
            matches!((left, right), (TypeIr::Number, TypeIr::Number))
                && matches!(rhs, LogicalExpr::Literal { value: LiteralIr::Number(n) }
                if integer(&n.numerator).is_ok_and(|n| !n.is_zero()))
        }
        BinaryOpIr::In | BinaryOpIr::NotIn => matches!(right, TypeIr::Array { items }
            if primitive(left) && base_type(items) == left),
    }
}

fn validate_local_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || matches!(name, "event" | "env") {
        return Err(format!("invalid or reserved local name `{name}`"));
    }
    Ok(())
}

/// Structural edges only. Expression binding edges are added by expression analysis.
fn inputs(operator: &LogicalOperator) -> Vec<PlanNodeId> {
    match operator {
        LogicalOperator::Scan { .. } => vec![],
        LogicalOperator::BindingRef { binding_root, .. } => vec![*binding_root],
        LogicalOperator::Join { left, right, .. } => vec![*left, *right],
        LogicalOperator::TemporalFilter { input, .. }
        | LogicalOperator::Filter { input, .. }
        | LogicalOperator::Aggregate { input, .. }
        | LogicalOperator::Sort { input, .. }
        | LogicalOperator::Limit { input, .. }
        | LogicalOperator::TopK { input, .. }
        | LogicalOperator::Project { input, .. }
        | LogicalOperator::Distinct { input }
        | LogicalOperator::Materialize { input, .. } => vec![*input],
    }
}

fn analyze_policy(
    plan: &LogicalProgramPlan,
    policy: &LogicalPolicyPlan,
) -> Result<PolicyAnalysis, String> {
    unique_names(policy.bindings.iter().map(|b| b.name.as_str()), "binding")?;
    let ctx = Context {
        plan,
        policy,
        bindings: policy
            .bindings
            .iter()
            .map(|b| (b.name.clone(), b))
            .collect(),
    };
    ctx.tool(&policy.trigger.tool)?;
    for (i, binding) in policy.bindings.iter().enumerate() {
        validate_local_name(&binding.name)?;
        validate_type(&binding.result_type)?;
        if binding.id.0 as usize != i {
            return Err("binding IDs must equal their vector indices".into());
        }
        let root = policy
            .nodes
            .get(binding.root.0 as usize)
            .ok_or("binding root is out of range")?;
        match &root.operator {
            LogicalOperator::Materialize { result_type, .. }
                if *result_type == binding.result_type => {}
            _ => {
                return Err(format!(
                    "binding `{}` root must materialize its declared result type",
                    binding.name
                ))
            }
        }
        if i > 0 && policy.bindings[i - 1].root > binding.root {
            return Err("binding roots must follow lexical binding order".into());
        }
    }
    let mut nodes = Vec::<NodeAnalysis>::new();
    let mut scopes = Vec::<Scope>::new();
    let mut local = Vec::<ExpressionProperties>::new();
    for (index, node) in policy.nodes.iter().enumerate() {
        let result = analyze_node(&ctx, node, index, &nodes, &scopes);
        let (properties, scope, expressions) =
            result.map_err(|e| format!("node {}: {e}", node.id.0))?;
        let mut conjuncts = Vec::new();
        if let LogicalOperator::Filter { predicate, .. } | LogicalOperator::Join { predicate, .. } =
            &node.operator
        {
            let mut leaves = Vec::new();
            ordered_conjuncts(predicate, &mut leaves);
            for expression in leaves {
                conjuncts.push(PredicateAnalysis {
                    expression: expression.clone(),
                    properties: ctx.expr(expression, &scope, index, &nodes)?.0,
                });
            }
        }
        nodes.push(NodeAnalysis {
            id: node.id,
            properties,
            local: expressions.clone(),
            conjuncts,
            demand: ConsumerDemand::default(),
            evaluation: EvaluationObligations::default(),
        });
        scopes.push(scope);
        local.push(expressions);
    }
    let trigger = policy
        .trigger
        .filters
        .iter()
        .map(|e| ctx.expr(e, &Scope::default(), 0, &nodes).map(|p| p.0))
        .collect::<Result<Vec<_>, _>>()?;
    let mut requirements = Vec::new();
    for (ordinal, requirement) in policy.requirements.iter().enumerate() {
        if requirement.ordinal as usize != ordinal {
            return Err("requirement ordinals must equal their vector indices".into());
        }
        requirements.push(
            ctx.expr(
                &requirement.expression,
                &Scope::default(),
                nodes.len(),
                &nodes,
            )?
            .0,
        );
    }
    // Validate even unreachable consumers: projection metadata is a contract,
    // never evidence that an omitted required field is nevertheless present.
    for node in &nodes {
        for required in &node.properties.required_fields {
            if let FieldSource::Node(source) = required.source {
                if let LogicalOperator::Scan {
                    required_fields: Some(available),
                    ..
                } = &policy.nodes[source.0 as usize].operator
                {
                    if !available.iter().any(|path| required.path.starts_with(path)) {
                        return Err(format!(
                            "node {}: scan {} projection omits required path {:?}",
                            node.id.0, source.0, required.path
                        ));
                    }
                }
            }
        }
    }
    backward(&ctx, &mut nodes, &local, &requirements)?;
    Ok(PolicyAnalysis {
        policy_id: policy.policy_id.clone(),
        nodes,
        trigger,
        requirements,
    })
}

fn ordered_conjuncts<'a>(expr: &'a LogicalExpr, out: &mut Vec<&'a LogicalExpr>) {
    if let LogicalExpr::Binary {
        op: BinaryOpIr::And,
        left,
        right,
    } = expr
    {
        ordered_conjuncts(left, out);
        ordered_conjuncts(right, out);
    } else {
        out.push(expr);
    }
}

fn analyze_node(
    ctx: &Context<'_>,
    node: &PlanNode,
    index: usize,
    nodes: &[NodeAnalysis],
    scopes: &[Scope],
) -> Result<(NodeProperties, Scope, ExpressionProperties), String> {
    if node.id.0 as usize != index {
        return Err("node IDs must equal their vector indices".into());
    }
    let edges = inputs(&node.operator);
    for input in &edges {
        if input.0 as usize >= index {
            return Err(format!("edge {} must point backward", input.0));
        }
    }
    let mut props = edges
        .first()
        .map(|id| nodes[id.0 as usize].properties.clone())
        .unwrap_or_else(NodeProperties::empty);
    let mut scope = edges
        .first()
        .map(|id| scopes[id.0 as usize].clone())
        .unwrap_or_default();
    let mut local = ExpressionProperties::constant();
    if scope.materialized && !matches!(node.operator, LogicalOperator::BindingRef { .. }) {
        return Err("materialized values must be read through BindingRef or binding paths".into());
    }
    match &node.operator {
        LogicalOperator::Scan {
            tool,
            status,
            alias,
            required_fields,
        } => {
            validate_local_name(alias)?;
            let ty = event_type(ctx.tool(tool)?, Some(*status));
            if let Some(paths) = required_fields {
                let mut seen = BTreeSet::new();
                for path in paths {
                    path_type(&ty, path)?;
                    if !seen.insert(path) {
                        return Err("duplicate scan required field".into());
                    }
                }
            }
            scope.aliases.insert(
                alias.clone(),
                Alias {
                    source: node.id,
                    ty,
                    raw: true,
                },
            );
            props.dependencies.history = true;
            props.dependencies.compile_time = false;
            props.temporal = TemporalBoundedness::Unbounded;
            let id_path = vec!["tool_call_id".to_owned()];
            if required_fields
                .as_ref()
                .is_none_or(|paths| paths.iter().any(|p| id_path.starts_with(p)))
            {
                props.uniqueness = vec![vec![UniqueKey::Field(RequiredField {
                    source: FieldSource::Node(node.id),
                    path: id_path,
                })]];
            }
        }
        LogicalOperator::BindingRef {
            binding,
            binding_name,
            binding_root,
            alias,
        } => {
            validate_local_name(alias)?;
            let known = ctx.binding(binding_name, index)?;
            if known.id != *binding || known.root != *binding_root {
                return Err("BindingRef ID, name and root disagree".into());
            }
            let TypeIr::Array { items } = &known.result_type else {
                return Err("BindingRef requires an array binding".into());
            };
            scope = Scope::default();
            scope.aliases.insert(
                alias.clone(),
                Alias {
                    source: node.id,
                    ty: (**items).clone(),
                    raw: false,
                },
            );
            props.dependencies.bindings.insert(*binding);
            props.dependencies.compile_time = false;
            props.ordering = OrderingProperty::Preserved;
            props.uniqueness.clear();
        }
        LogicalOperator::TemporalFilter {
            input,
            scope: temporal,
        } => {
            if scope.aliases.len() != 1
                || !scope.aliases.values().all(|a| a.raw)
                || scope.grouped
                || scope.projected
            {
                return Err("temporal filter requires one raw relation".into());
            }
            let source = FieldSource::Node(scope.aliases.values().next().unwrap().source);
            let path = match temporal {
                LogicalTemporalScope::Before { anchor } => {
                    if !matches!(anchor, LogicalExpr::Path { root: PathRootIr::Event, segments } if segments.as_slice() == ["step"])
                    {
                        return Err("BEFORE anchor must be event.step".into());
                    }
                    local.union(&ctx.expr(anchor, &scope, index, nodes)?.0);
                    vec!["step".into()]
                }
                LogicalTemporalScope::WithinSteps { steps } => {
                    if *steps == 0 {
                        props.cardinality = CardinalityBound::Known(0);
                    }
                    if matches!(
                        ctx.policy.nodes[input.0 as usize].operator,
                        LogicalOperator::Scan { .. } | LogicalOperator::TemporalFilter { .. }
                    ) {
                        props.temporal = TemporalBoundedness::Bounded;
                    }
                    // Do not assume steps are dense or unique in an arbitrary logical input.
                    vec!["step".into()]
                }
                LogicalTemporalScope::WithinDuration { nanoseconds } => {
                    if !integer(nanoseconds)?.is_positive() {
                        return Err("duration window must be positive".into());
                    }
                    if matches!(
                        ctx.policy.nodes[input.0 as usize].operator,
                        LogicalOperator::Scan { .. } | LogicalOperator::TemporalFilter { .. }
                    ) {
                        props.temporal = TemporalBoundedness::Bounded;
                    }
                    vec!["metadata".into(), "timestamp".into()]
                }
            };
            local.required_fields.insert(RequiredField {
                source,
                path: path.clone(),
            });
            local.required_fields.insert(RequiredField {
                source: FieldSource::Event,
                path,
            });
            local.dependencies.event = true;
            local.dependencies.compile_time = false;
        }
        LogicalOperator::Filter {
            phase, predicate, ..
        } => {
            if scope.projected || (*phase == FilterPhase::Having) != scope.grouped {
                return Err("filter phase does not match its input stage".into());
            }
            let (p, ty) = ctx.expr(predicate, &scope, index, nodes)?;
            local.union(&p);
            local.may_error |= !matches!(base_type(&ty), TypeIr::Boolean);
        }
        LogicalOperator::Join {
            right, predicate, ..
        } => {
            let rhs = &scopes[right.0 as usize];
            if scope.projected || scope.grouped || rhs.projected || rhs.grouped || rhs.materialized
            {
                return Err("join requires unprojected, ungrouped relations".into());
            }
            for (name, alias) in &rhs.aliases {
                if scope.aliases.insert(name.clone(), alias.clone()).is_some() {
                    return Err(format!("duplicate join alias `{name}`"));
                }
            }
            let other = &nodes[right.0 as usize].properties;
            props.include(&other.expression());
            props.cardinality = props.cardinality.product(other.cardinality);
            props.temporal = props.temporal.union(other.temporal);
            props.ordering = OrderingProperty::Unknown;
            props.uniqueness.clear();
            let (p, ty) = ctx.expr(predicate, &scope, index, nodes)?;
            local.union(&p);
            local.may_error |= !matches!(base_type(&ty), TypeIr::Boolean);
        }
        LogicalOperator::Aggregate {
            group_keys,
            aggregates,
            ..
        } => {
            if scope.projected || scope.grouped {
                return Err("aggregate requires raw relation rows".into());
            }
            if group_keys.is_empty() && aggregates.is_empty() {
                return Err("empty aggregate operator".into());
            }
            let mut output = Scope {
                grouped: true,
                ..Scope::default()
            };
            for key in group_keys {
                let p = ctx.expr(&key.expression, &scope, index, nodes)?.0;
                local.union(&p);
                if output.groups.insert(key.slot, p).is_some() {
                    return Err("duplicate group slot".into());
                }
            }
            for aggregate in aggregates {
                let mut p = ExpressionProperties::constant();
                if let Some(argument) = &aggregate.argument {
                    p.union(&ctx.expr(argument, &scope, index, nodes)?.0);
                }
                match aggregate.function {
                    AggregateIr::Count => {}
                    AggregateIr::Sum | AggregateIr::Min | AggregateIr::Max => {
                        if aggregate.argument.is_none() {
                            return Err("aggregate requires an argument".into());
                        }
                        p.may_missing = true;
                        p.may_error = true;
                    }
                }
                local.union(&p);
                if output.aggregates.insert(aggregate.slot, p).is_some() {
                    return Err("duplicate aggregate slot".into());
                }
            }
            scope = output;
            props.cardinality = if group_keys.is_empty() {
                CardinalityBound::Known(1)
            } else {
                props.cardinality
            };
            props.ordering = OrderingProperty::Unknown;
            props.uniqueness = vec![group_keys
                .iter()
                .map(|key| UniqueKey::GroupSlot(key.slot))
                .collect()];
        }
        LogicalOperator::Sort { keys, .. } | LogicalOperator::TopK { keys, .. } => {
            if keys.is_empty() {
                return Err("sort requires at least one key".into());
            }
            if scope.projected {
                return Err("sort keys are unavailable after projection".into());
            }
            for key in keys {
                match &key.key {
                    LogicalSortKeyKind::Expression { expression } => {
                        let (p, ty) = ctx.expr(expression, &scope, index, nodes)?;
                        local.union(&p);
                        local.may_error |= !ordered_primitive(&ty);
                    }
                    LogicalSortKeyKind::Stable { alias, key } => {
                        let a = scope
                            .aliases
                            .get(alias)
                            .ok_or_else(|| format!("stable key alias `{alias}` is out of scope"))?;
                        let path = match key {
                            StableKeyIr::Step if a.raw => vec!["step".into()],
                            StableKeyIr::ToolCallId if a.raw => vec!["tool_call_id".into()],
                            StableKeyIr::BindingPosition if !a.raw => vec![],
                            _ => return Err("stable key does not match relation kind".into()),
                        };
                        if *key != StableKeyIr::BindingPosition {
                            local.required_fields.insert(RequiredField {
                                source: FieldSource::Node(a.source),
                                path,
                            });
                        }
                    }
                }
            }
            props.ordering = OrderingProperty::Explicit(keys.clone());
            if let LogicalOperator::TopK { count, .. } = &node.operator {
                props.cardinality = props.cardinality.cap(*count);
            }
        }
        LogicalOperator::Limit { count, .. } => {
            props.cardinality = props.cardinality.cap(*count);
        }
        LogicalOperator::Project { expression, .. } => {
            if scope.projected {
                return Err("projection expression has no row scope".into());
            }
            let (p, ty) = ctx.expr(expression, &scope, index, nodes)?;
            local.union(&p);
            scope = Scope {
                projected: true,
                projected_type: Some(ty),
                ..Scope::default()
            };
            props.uniqueness.clear();
            if !matches!(props.ordering, OrderingProperty::Unknown) {
                props.ordering = OrderingProperty::Preserved;
            }
        }
        LogicalOperator::Distinct { .. } => {
            if !scope.projected {
                return Err("distinct requires projected values".into());
            }
            // Do not promise which duplicate is kept without an executor contract.
            props.ordering = OrderingProperty::Unknown;
            props.uniqueness.clear();
            local.may_error = true;
        }
        LogicalOperator::Materialize {
            mode, result_type, ..
        } => {
            props.uniqueness.clear();
            validate_type(result_type)?;
            if !scope.projected {
                return Err("materialize requires projected values".into());
            }
            match mode {
                MaterializeMode::Array => {
                    if !matches!(result_type, TypeIr::Array { .. }) {
                        return Err("array materialization needs array result type".into());
                    }
                }
                MaterializeMode::OptionalSingle => {
                    if !matches!(result_type, TypeIr::Optional { .. }) {
                        return Err("optional materialization needs optional result type".into());
                    }
                    props.may_missing = true;
                    if !matches!(props.cardinality, CardinalityBound::Known(0 | 1)) {
                        props.may_error = true;
                    }
                }
                MaterializeMode::Scalar => {
                    // An upper bound of one does not prove exactly one row.
                    props.may_missing = true;
                    props.may_error = true;
                }
            }
            let expected = match (mode, result_type) {
                (MaterializeMode::Array, TypeIr::Array { items }) => items.as_ref(),
                (MaterializeMode::OptionalSingle, TypeIr::Optional { inner }) => inner.as_ref(),
                _ => result_type,
            };
            match compatible_type(scope.projected_type.as_ref().unwrap(), expected) {
                Some(true) => {}
                Some(false) => {
                    return Err("materialized result type disagrees with projection".into())
                }
                None => {
                    props.may_missing = true;
                    props.may_error = true;
                }
            }
            scope = Scope {
                materialized: true,
                ..Scope::default()
            };
        }
    }
    // Binding paths are real DAG edges, including their transitive history bounds.
    for binding in &local.dependencies.bindings {
        let root = ctx.policy.bindings[binding.0 as usize].root;
        props.temporal = props
            .temporal
            .union(nodes[root.0 as usize].properties.temporal);
        // EXISTS can handle a missing value, but cannot cancel failure while
        // evaluating the binding that supplies it.
        props.include(&nodes[root.0 as usize].properties.expression());
    }
    props.include(&local);
    Ok((props, scope, local))
}

// None is an unproven type contract, not a successful validation proof.
fn compatible_type(actual: &TypeIr, expected: &TypeIr) -> Option<bool> {
    match (base_type(actual), base_type(expected)) {
        (TypeIr::Any, _) | (_, TypeIr::Any) => None,
        (TypeIr::Array { items: a }, TypeIr::Array { items: b }) => compatible_type(a, b),
        (TypeIr::Object { fields: a }, TypeIr::Object { fields: b }) => {
            let mut known = true;
            for expected in b {
                let Some(actual) = a.iter().find(|f| f.name == expected.name) else {
                    if expected.optional {
                        continue;
                    }
                    return Some(false);
                };
                match compatible_type(&actual.ty, &expected.ty) {
                    Some(false) => return Some(false),
                    None => known = false,
                    Some(true) => {}
                }
            }
            if known {
                Some(true)
            } else {
                None
            }
        }
        (a, b) => Some(a == b),
    }
}

fn backward(
    ctx: &Context<'_>,
    nodes: &mut [NodeAnalysis],
    local: &[ExpressionProperties],
    requirements: &[ExpressionProperties],
) -> Result<(), String> {
    // Bindings are lazy; existence and value demands impose different obligations.
    debug_assert_eq!(requirements.len(), ctx.policy.requirements.len());
    for requirement in &ctx.policy.requirements {
        seed_demand(ctx, &requirement.expression, nodes);
    }
    for index in (0..nodes.len()).rev() {
        let op = &ctx.policy.nodes[index].operator;
        let needed =
            nodes[index].evaluation.required || nodes[index].demand.rows != RowDemand::None;
        if !needed {
            continue;
        }
        let p = &nodes[index].properties;
        let mut demand = nodes[index].demand.clone();
        // Lazy evaluation: an operator's own expressions run only when its
        // output values or ordering are demanded. Row-determining operators
        // (scans, scopes, filters, joins, aggregation) always run when reached.
        let evaluates = match op {
            LogicalOperator::Sort { .. } | LogicalOperator::TopK { .. } => {
                demand.ordering || demand.values
            }
            LogicalOperator::Project { .. } | LogicalOperator::Distinct { .. } => demand.values,
            _ => true,
        };
        nodes[index].evaluation.required = true;
        nodes[index].evaluation.preserve_missing = evaluates && p.may_missing;
        nodes[index].evaluation.preserve_errors = evaluates && p.may_error;
        if evaluates {
            nodes[index]
                .evaluation
                .required_fields
                .extend(local[index].required_fields.iter().cloned());
            demand
                .required_fields
                .extend(local[index].required_fields.iter().cloned());
        }
        let mut evaluation_fields = nodes[index].evaluation.required_fields.clone();
        match op {
            LogicalOperator::Scan {
                alias: _,
                required_fields,
                ..
            } => {
                if demand.values {
                    demand.required_fields.insert(RequiredField {
                        source: FieldSource::Node(nodes[index].id),
                        path: vec![],
                    });
                }
                nodes[index].demand.required_fields = demand.required_fields.clone();
                if let Some(available) = required_fields {
                    for required in demand
                        .required_fields
                        .iter()
                        .chain(evaluation_fields.iter())
                    {
                        if required.source == FieldSource::Node(nodes[index].id)
                            && !available.iter().any(|p| required.path.starts_with(p))
                        {
                            return Err(format!(
                                "node {index}: scan projection omits required path {:?}",
                                required.path
                            ));
                        }
                    }
                }
            }
            LogicalOperator::BindingRef { .. } => {
                // Alias paths address array elements. Demand the whole binding until a
                // projection-aware element-to-output mapping can be proven.
                demand = ConsumerDemand::all();
            }
            LogicalOperator::TemporalFilter { .. }
            | LogicalOperator::Filter { .. }
            | LogicalOperator::Join { .. } => {
                if demand.rows != RowDemand::None {
                    demand.rows = RowDemand::All;
                }
            }
            LogicalOperator::Aggregate { .. } => {
                demand.rows = RowDemand::All;
                demand.values = false;
                demand.ordering = false;
            }
            LogicalOperator::Sort { .. } | LogicalOperator::TopK { .. } => {
                if evaluates {
                    demand.rows = RowDemand::All;
                }
                demand.ordering = false;
            }
            LogicalOperator::Limit { count, .. } => {
                demand.rows = match demand.rows {
                    RowDemand::None => RowDemand::None,
                    RowDemand::All => RowDemand::Prefix(*count),
                    RowDemand::Prefix(n) => RowDemand::Prefix(n.min(*count)),
                };
                // Which rows form the prefix depends on order only if their
                // values are observed; an existence probe does not care.
                demand.ordering |= demand.values;
            }
            LogicalOperator::Project { .. } => {
                demand.values = false;
            }
            LogicalOperator::Distinct { .. } => {
                if evaluates {
                    demand.rows = RowDemand::All;
                    demand.values = true;
                }
            }
            LogicalOperator::Materialize { mode, .. } => {
                if demand.rows != RowDemand::None {
                    demand.rows = match mode {
                        MaterializeMode::Array => demand.rows,
                        // An existence probe on an optional single row needs one row.
                        MaterializeMode::OptionalSingle if !demand.values => demand.rows,
                        MaterializeMode::Scalar | MaterializeMode::OptionalSingle => RowDemand::All,
                    };
                }
                // Scalar existence seeds a value demand; row existence skips projection.
            }
        }
        if evaluates {
            evaluation_fields.extend(local[index].required_fields.iter().cloned());
        }
        nodes[index].evaluation.all_input_rows =
            !inputs(op).is_empty() && demand.rows == RowDemand::All;
        for input in inputs(op) {
            let target = &mut nodes[input.0 as usize];
            target.demand.union(&demand);
            target.evaluation.required = true;
            target
                .evaluation
                .required_fields
                .extend(evaluation_fields.iter().cloned());
        }
        for binding in &local[index].dependencies.bindings {
            let root = ctx.policy.bindings[binding.0 as usize].root.0 as usize;
            nodes[root].demand.union(&ConsumerDemand::all());
            nodes[root].evaluation.required = true;
        }
    }
    Ok(())
}

fn seed_demand(ctx: &Context<'_>, expression: &LogicalExpr, nodes: &mut [NodeAnalysis]) {
    match expression {
        LogicalExpr::Path {
            root: PathRootIr::Binding(name),
            ..
        } => {
            let binding = ctx.bindings[name];
            nodes[binding.root.0 as usize]
                .demand
                .union(&ConsumerDemand::all());
        }
        LogicalExpr::Unary {
            op: UnaryOpIr::Exists | UnaryOpIr::NotExists,
            expression,
        } => {
            if let LogicalExpr::Path {
                root: PathRootIr::Binding(name),
                segments,
            } = expression.as_ref()
            {
                let binding = ctx.bindings[name];
                // `EXISTS` on a row-shaped binding asks only whether a row survives:
                // no ordering, no projection. Scalar aggregates are evaluated fully.
                let row_shaped = matches!(
                    ctx.policy.nodes[binding.root.0 as usize].operator,
                    LogicalOperator::Materialize {
                        mode: MaterializeMode::Array | MaterializeMode::OptionalSingle,
                        ..
                    }
                );
                if segments.is_empty() && row_shaped {
                    nodes[binding.root.0 as usize]
                        .demand
                        .union(&ConsumerDemand {
                            rows: RowDemand::Prefix(1),
                            ..ConsumerDemand::default()
                        });
                    return;
                }
            }
            seed_demand(ctx, expression, nodes);
        }
        LogicalExpr::Unary { expression, .. } => seed_demand(ctx, expression, nodes),
        LogicalExpr::Binary { left, right, .. } => {
            seed_demand(ctx, left, nodes);
            seed_demand(ctx, right, nodes);
        }
        LogicalExpr::Array { items } => {
            for item in items {
                seed_demand(ctx, item, nodes);
            }
        }
        LogicalExpr::Record { fields } => {
            for field in fields {
                seed_demand(ctx, &field.value, nodes);
            }
        }
        LogicalExpr::CollectionQuantifier {
            collection,
            predicate,
            ..
        } => {
            seed_demand(ctx, collection, nodes);
            seed_demand(ctx, predicate, nodes);
        }
        LogicalExpr::Literal { .. }
        | LogicalExpr::Path { .. }
        | LogicalExpr::GroupSlot { .. }
        | LogicalExpr::AggregateSlot { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::optimizer::reference::{
        evaluate_plan_binding, Event, EventStatus, Fault, Input, Value,
    };
    use proptest::prelude::*;

    fn boolean() -> LogicalExpr {
        LogicalExpr::Literal {
            value: LiteralIr::Boolean(true),
        }
    }

    fn number(n: i64) -> LogicalExpr {
        LogicalExpr::Literal {
            value: LiteralIr::Number(ExactNumberIr {
                numerator: n.to_string(),
                denominator: "1".into(),
            }),
        }
    }

    fn path(root: PathRootIr, parts: &[&str]) -> LogicalExpr {
        LogicalExpr::Path {
            root,
            segments: parts.iter().map(|s| (*s).into()).collect(),
        }
    }

    fn raw(name: &str) -> LogicalExpr {
        path(PathRootIr::Alias("r".into()), &["args", name])
    }

    fn binary(op: BinaryOpIr, left: LogicalExpr, right: LogicalExpr) -> LogicalExpr {
        LogicalExpr::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        }
    }

    fn scan(alias: &str) -> LogicalOperator {
        LogicalOperator::Scan {
            tool: "tool".into(),
            status: HistoricalStatusIr::Completed,
            alias: alias.into(),
            required_fields: None,
        }
    }

    fn array_type() -> TypeIr {
        TypeIr::Array {
            items: Box::new(TypeIr::Number),
        }
    }

    fn program(operators: Vec<LogicalOperator>) -> LogicalProgramPlan {
        let mut optional = field("optional", TypeIr::Number);
        optional.optional = true;
        LogicalProgramPlan {
            plan_version: LOGICAL_PLAN_VERSION,
            source_ir_version: crate::core_ir::ir::CORE_IR_VERSION,
            catalog: LogicalCatalog {
                tools: vec![ToolSchemaIr {
                    name: "tool".into(),
                    args: vec![
                        field("x", TypeIr::Number),
                        field("y", TypeIr::Number),
                        field("flag", TypeIr::Boolean),
                        field("dynamic", TypeIr::Any),
                        optional,
                        field(
                            "nested",
                            TypeIr::Object {
                                fields: vec![field("value", TypeIr::Number)],
                            },
                        ),
                    ],
                    result: vec![field("ok", TypeIr::Boolean)],
                }],
                environment: Some(EnvironmentSchemaIr {
                    fields: vec![field("threshold", TypeIr::Number)],
                }),
                agents: vec!["agent".into()],
            },
            runtime: RuntimeDefaultsIr {
                unmatched_tool: DecisionIr::Block,
                malformed_event: DecisionIr::Block,
                missing_value: DecisionIr::Block,
                evaluation_error: DecisionIr::Block,
                max_lateness: None,
            },
            bundle: LogicalBundlePlan {
                policy_bundle_id: "bundle".into(),
                version: "1".into(),
                environment_id: "env".into(),
                policies: vec![LogicalPolicyPlan {
                    policy_id: "policy".into(),
                    description: String::new(),
                    trigger: TriggerPlan {
                        tool: "tool".into(),
                        filters: vec![],
                    },
                    bindings: vec![],
                    requirements: vec![],
                    effects: LogicalEffects {
                        on_pass: DecisionIr::Allow,
                        on_fail: DecisionIr::Block,
                        on_missing: DecisionIr::Block,
                        on_error: DecisionIr::Block,
                    },
                    nodes: operators
                        .into_iter()
                        .enumerate()
                        .map(|(i, operator)| PlanNode {
                            id: PlanNodeId(i as u32),
                            operator,
                        })
                        .collect(),
                }],
            },
        }
    }

    fn binding(plan: &mut LogicalProgramPlan, name: &str, root: u32, result_type: TypeIr) {
        let policy = &mut plan.bundle.policies[0];
        policy.bindings.push(LogicalBindingPlan {
            id: BindingPlanId(policy.bindings.len() as u32),
            name: name.into(),
            root: PlanNodeId(root),
            result_type,
        });
    }

    fn requirement(plan: &mut LogicalProgramPlan, expression: LogicalExpr) {
        let policy = &mut plan.bundle.policies[0];
        policy.requirements.push(RequirementPlan {
            ordinal: policy.requirements.len() as u32,
            expression,
        });
    }

    fn bound_program(expression: LogicalExpr) -> LogicalProgramPlan {
        let mut p = program(vec![
            scan("r"),
            LogicalOperator::Project {
                input: PlanNodeId(0),
                expression,
            },
            LogicalOperator::Materialize {
                input: PlanNodeId(1),
                mode: MaterializeMode::Array,
                result_type: array_type(),
            },
        ]);
        binding(&mut p, "values", 2, array_type());
        p
    }

    fn invalid(plan: &LogicalProgramPlan, fragment: &str) {
        let error = analyze(plan).unwrap_err();
        assert!(
            error.contains(fragment),
            "expected {fragment:?}, got {error:?}"
        );
    }

    #[test]
    fn validates_ids_backward_edges_and_binding_roots() {
        let mut p = bound_program(raw("x"));
        p.bundle.policies[0].nodes[1].id = PlanNodeId(9);
        invalid(&p, "node IDs");
        p.bundle.policies[0].nodes[1].id = PlanNodeId(1);
        p.bundle.policies[0].nodes[1].operator = LogicalOperator::Project {
            input: PlanNodeId(1),
            expression: raw("x"),
        };
        invalid(&p, "backward");
        let mut p = bound_program(raw("x"));
        p.bundle.policies[0].bindings[0].root = PlanNodeId(99);
        invalid(&p, "out of range");
        p.bundle.policies[0].bindings[0].root = PlanNodeId(1);
        invalid(&p, "must materialize");
        let mut p = bound_program(raw("x"));
        p.bundle.policies[0].bindings[0].id = BindingPlanId(1);
        invalid(&p, "binding IDs");
    }

    #[test]
    fn validates_catalog_and_schema_paths() {
        let mut p = bound_program(raw("typo"));
        invalid(&p, "unknown field");
        p.bundle.policies[0].trigger.tool = "absent".into();
        invalid(&p, "unknown tool");
        let mut p = bound_program(raw("x"));
        p.catalog.tools.push(p.catalog.tools[0].clone());
        invalid(&p, "duplicate tool");
        let mut p = bound_program(raw("x"));
        p.catalog.tools[0].args.push(field("x", TypeIr::String));
        invalid(&p, "duplicate field");
        let mut p = bound_program(raw("x"));
        p.catalog.agents.push("agent".into());
        invalid(&p, "duplicate agent");
    }

    #[test]
    fn primitive_paths_and_operations_are_total_but_optional_and_any_are_not() {
        for expression in [
            raw("x"),
            binary(BinaryOpIr::Add, raw("x"), number(1)),
            binary(BinaryOpIr::Divide, raw("x"), number(2)),
        ] {
            let a = analyze(&bound_program(expression)).unwrap();
            assert!(a.policies[0].nodes.iter().all(NodeAnalysis::is_total));
        }
        for expression in [
            raw("optional"),
            raw("dynamic"),
            binary(BinaryOpIr::Divide, raw("x"), number(0)),
            binary(BinaryOpIr::Divide, raw("x"), raw("y")),
        ] {
            assert!(!analyze(&bound_program(expression)).unwrap().policies[0].nodes[1].is_total());
        }
        let mut p = bound_program(path(
            PathRootIr::Alias("r".into()),
            &["args", "nested", "value"],
        ));
        p.catalog.tools[0].args.last_mut().unwrap().optional = true;
        let a = analyze(&p).unwrap();
        assert!(a.policies[0].nodes[1].properties.may_missing);
    }

    #[test]
    fn filter_and_join_totality_includes_both_input_subtrees() {
        let predicate = binary(
            BinaryOpIr::And,
            binary(BinaryOpIr::Eq, raw("x"), number(1)),
            binary(BinaryOpIr::Neq, raw("flag"), boolean()),
        );
        let mut p = program(vec![
            scan("r"),
            LogicalOperator::Filter {
                input: PlanNodeId(0),
                phase: FilterPhase::Where,
                predicate,
            },
            scan("s"),
            LogicalOperator::Join {
                left: PlanNodeId(1),
                right: PlanNodeId(2),
                predicate: boolean(),
            },
        ]);
        assert!(analyze(&p).unwrap().policies[0].nodes[3].is_total());
        p.bundle.policies[0].nodes[1].operator = LogicalOperator::Filter {
            input: PlanNodeId(0),
            phase: FilterPhase::Where,
            predicate: binary(BinaryOpIr::Eq, raw("optional"), number(1)),
        };
        assert!(
            analyze(&p).unwrap().policies[0].nodes[3]
                .properties
                .may_missing
        );
    }

    #[test]
    fn quantifier_variables_are_lexical_and_do_not_leak() {
        let quantified = LogicalExpr::CollectionQuantifier {
            quantifier: CollectionQuantifierIr::All,
            variable: "v".into(),
            collection: Box::new(LogicalExpr::Array {
                items: vec![number(1)],
            }),
            predicate: Box::new(binary(
                BinaryOpIr::Eq,
                path(PathRootIr::Variable("v".into()), &[]),
                number(1),
            )),
        };
        let mut p = program(vec![]);
        requirement(&mut p, quantified.clone());
        analyze(&p).unwrap();
        requirement(&mut p, path(PathRootIr::Variable("v".into()), &[]));
        invalid(&p, "out of scope");
        p.bundle.policies[0].requirements.pop();
        if let LogicalExpr::CollectionQuantifier { collection, .. } =
            &mut p.bundle.policies[0].requirements[0].expression
        {
            **collection = path(PathRootIr::Variable("v".into()), &[]);
        }
        invalid(&p, "out of scope");
    }

    #[test]
    fn alias_and_aggregate_slots_do_not_escape_their_stages() {
        let mut p = bound_program(raw("x"));
        requirement(&mut p, raw("x"));
        invalid(&p, "alias `r` is out of scope");
        let p = bound_program(LogicalExpr::AggregateSlot {
            slot: AggregateSlotId(0),
        });
        invalid(&p, "aggregate slot 0 is out of scope");
        let mut p = program(vec![
            scan("r"),
            LogicalOperator::Aggregate {
                input: PlanNodeId(0),
                group_keys: vec![],
                aggregates: vec![LogicalAggregate {
                    slot: AggregateSlotId(4),
                    function: AggregateIr::Count,
                    argument: None,
                }],
            },
            LogicalOperator::Project {
                input: PlanNodeId(1),
                expression: raw("x"),
            },
        ]);
        invalid(&p, "out of scope");
        p.bundle.policies[0].nodes[2].operator = LogicalOperator::Project {
            input: PlanNodeId(1),
            expression: LogicalExpr::AggregateSlot {
                slot: AggregateSlotId(4),
            },
        };
        let a = analyze(&p).unwrap();
        assert_eq!(
            a.policies[0].nodes[1].properties.cardinality,
            CardinalityBound::Known(1)
        );
        if let LogicalOperator::Aggregate { aggregates, .. } =
            &mut p.bundle.policies[0].nodes[1].operator
        {
            aggregates.push(aggregates[0].clone());
        }
        invalid(&p, "duplicate aggregate slot");
    }

    #[test]
    fn binding_refs_and_binding_paths_are_transitive_dag_edges() {
        let mut p = bound_program(binary(
            BinaryOpIr::Add,
            raw("x"),
            path(PathRootIr::Environment, &["threshold"]),
        ));
        p.bundle.policies[0].nodes.extend([
            PlanNode {
                id: PlanNodeId(3),
                operator: LogicalOperator::BindingRef {
                    binding: BindingPlanId(0),
                    binding_name: "values".into(),
                    binding_root: PlanNodeId(2),
                    alias: "v".into(),
                },
            },
            PlanNode {
                id: PlanNodeId(4),
                operator: LogicalOperator::Filter {
                    input: PlanNodeId(3),
                    phase: FilterPhase::Where,
                    predicate: LogicalExpr::Unary {
                        op: UnaryOpIr::Exists,
                        expression: Box::new(path(PathRootIr::Binding("values".into()), &[])),
                    },
                },
            },
        ]);
        let a = analyze(&p).unwrap();
        let deps = &a.policies[0].nodes[4].properties.dependencies;
        assert!(deps.history && deps.environment && !deps.compile_time);
        assert!(deps.bindings.contains(&BindingPlanId(0)));
        if let LogicalOperator::BindingRef { binding, .. } =
            &mut p.bundle.policies[0].nodes[3].operator
        {
            *binding = BindingPlanId(8);
        }
        invalid(&p, "disagree");
        let p = bound_program(path(PathRootIr::Binding("values".into()), &[]));
        invalid(&p, "forward or self");
    }

    #[test]
    fn trigger_cannot_reference_bindings_but_requirements_can() {
        let mut p = bound_program(raw("x"));
        let expression = LogicalExpr::Unary {
            op: UnaryOpIr::Exists,
            expression: Box::new(path(PathRootIr::Binding("values".into()), &[])),
        };
        requirement(&mut p, expression.clone());
        analyze(&p).unwrap();
        p.bundle.policies[0].trigger.filters.push(expression);
        invalid(&p, "forward or self");
    }

    #[test]
    fn shared_consumer_demands_are_unioned_and_existence_is_a_prefix() {
        let mut p = bound_program(raw("x"));
        requirement(
            &mut p,
            LogicalExpr::Unary {
                op: UnaryOpIr::Exists,
                expression: Box::new(path(PathRootIr::Binding("values".into()), &[])),
            },
        );
        let a = analyze(&p).unwrap();
        assert_eq!(a.policies[0].nodes[2].demand.rows, RowDemand::Prefix(1));
        // Existence never evaluates the projection: no eager rows, no fields.
        assert!(!a.policies[0].nodes[1].evaluation.all_input_rows);
        assert!(!a.policies[0].nodes[1].evaluation.preserve_errors);
        assert!(a.policies[0].nodes[0]
            .evaluation
            .required_fields
            .iter()
            .all(|field| field.path.first().map(String::as_str) != Some("args")));
        requirement(
            &mut p,
            binary(
                BinaryOpIr::Eq,
                path(PathRootIr::Binding("values".into()), &[]),
                LogicalExpr::Array { items: vec![] },
            ),
        );
        let a = analyze(&p).unwrap();
        assert_eq!(a.policies[0].nodes[2].demand.rows, RowDemand::All);
        assert!(a.policies[0].nodes[2].demand.values);
        assert!(a.policies[0].nodes[1].evaluation.all_input_rows);
        assert!(a.policies[0].nodes[0]
            .evaluation
            .required_fields
            .contains(&RequiredField {
                source: FieldSource::Node(PlanNodeId(0)),
                path: vec!["args".into(), "x".into()],
            }));
    }

    #[test]
    fn shared_scan_keeps_fields_from_every_value_consumer_and_none_from_existence() {
        let mut p = bound_program(raw("x"));
        p.bundle.policies[0].nodes.extend([
            PlanNode {
                id: PlanNodeId(3),
                operator: LogicalOperator::Project {
                    input: PlanNodeId(0),
                    expression: raw("y"),
                },
            },
            PlanNode {
                id: PlanNodeId(4),
                operator: LogicalOperator::Materialize {
                    input: PlanNodeId(3),
                    mode: MaterializeMode::Array,
                    result_type: array_type(),
                },
            },
        ]);
        binding(&mut p, "others", 4, array_type());
        let field = |name: &str| RequiredField {
            source: FieldSource::Node(PlanNodeId(0)),
            path: vec!["args".into(), name.into()],
        };
        let exists = |name: &str| LogicalExpr::Unary {
            op: UnaryOpIr::Exists,
            expression: Box::new(path(PathRootIr::Binding(name.into()), &[])),
        };
        let mut existence_only = p.clone();
        for name in ["values", "others"] {
            requirement(&mut existence_only, exists(name));
        }
        let a = analyze(&existence_only).unwrap();
        let scan = &a.policies[0].nodes[0];
        assert_eq!(scan.demand.rows, RowDemand::Prefix(1));
        assert!(scan.evaluation.required);
        assert!(!scan.evaluation.required_fields.contains(&field("x")));
        assert!(!scan.evaluation.required_fields.contains(&field("y")));

        // Demanding both values requires both projections' fields from the shared scan.
        for name in ["values", "others"] {
            requirement(
                &mut p,
                binary(
                    BinaryOpIr::Eq,
                    path(PathRootIr::Binding(name.into()), &[]),
                    LogicalExpr::Array { items: vec![] },
                ),
            );
        }
        let a = analyze(&p).unwrap();
        let scan = &a.policies[0].nodes[0];
        assert_eq!(scan.demand.rows, RowDemand::All);
        assert!(scan.evaluation.required_fields.contains(&field("x")));
        assert!(scan.evaluation.required_fields.contains(&field("y")));
    }

    #[test]
    fn topk_keys_are_obligations_only_when_ordering_is_demanded() {
        let mut p = program(vec![
            scan("r"),
            LogicalOperator::TopK {
                input: PlanNodeId(0),
                count: 0,
                keys: vec![LogicalSortKey {
                    direction: OrderDirectionIr::Asc,
                    key: LogicalSortKeyKind::Expression {
                        expression: binary(BinaryOpIr::Divide, raw("x"), number(0)),
                    },
                }],
            },
            LogicalOperator::Limit {
                input: PlanNodeId(1),
                count: 0,
            },
            LogicalOperator::Project {
                input: PlanNodeId(2),
                expression: number(1),
            },
            LogicalOperator::Materialize {
                input: PlanNodeId(3),
                mode: MaterializeMode::Array,
                result_type: array_type(),
            },
        ]);
        binding(&mut p, "values", 4, array_type());
        requirement(
            &mut p,
            LogicalExpr::Unary {
                op: UnaryOpIr::Exists,
                expression: Box::new(path(PathRootIr::Binding("values".into()), &[])),
            },
        );
        let a = analyze(&p).unwrap();
        for i in 1..5 {
            assert_eq!(
                a.policies[0].nodes[i].properties.cardinality,
                CardinalityBound::Known(0)
            );
            // Forward facts stay conservative: the key can fail.
            assert!(a.policies[0].nodes[i].properties.may_error);
        }
        // Existence demands no ordering, so the failing key is never an obligation.
        assert!(!a.policies[0].nodes[1].evaluation.preserve_errors);
        assert!(!a.policies[0].nodes[1].evaluation.all_input_rows);

        requirement(
            &mut p,
            binary(
                BinaryOpIr::Eq,
                path(PathRootIr::Binding("values".into()), &[]),
                LogicalExpr::Array { items: vec![] },
            ),
        );
        let a = analyze(&p).unwrap();
        assert!(a.policies[0].nodes[1].evaluation.preserve_errors);
        assert!(a.policies[0].nodes[1].evaluation.all_input_rows);
    }

    #[test]
    fn temporal_bounds_are_not_cardinality_or_limit_bounds() {
        let p = program(vec![
            scan("r"),
            LogicalOperator::TemporalFilter {
                input: PlanNodeId(0),
                scope: LogicalTemporalScope::WithinDuration {
                    nanoseconds: "100".into(),
                },
            },
            LogicalOperator::Limit {
                input: PlanNodeId(0),
                count: 1,
            },
        ]);
        let a = analyze(&p).unwrap();
        assert_eq!(
            a.policies[0].nodes[1].properties.temporal,
            TemporalBoundedness::Bounded
        );
        assert_eq!(
            a.policies[0].nodes[1].properties.cardinality,
            CardinalityBound::Unknown
        );
        assert_eq!(
            a.policies[0].nodes[2].properties.temporal,
            TemporalBoundedness::Unbounded
        );
        assert_eq!(
            a.policies[0].nodes[2].properties.cardinality,
            CardinalityBound::Known(1)
        );
        assert_eq!(
            CardinalityBound::Known(u64::MAX).product(CardinalityBound::Known(2)),
            CardinalityBound::Unknown
        );
    }

    #[test]
    fn scan_projection_must_cover_evaluation_fields_including_whole_records() {
        let mut p = bound_program(raw("x"));
        if let LogicalOperator::Scan {
            required_fields, ..
        } = &mut p.bundle.policies[0].nodes[0].operator
        {
            *required_fields = Some(vec![vec!["args".into()]]);
        }
        analyze(&p).unwrap();
        if let LogicalOperator::Scan {
            required_fields, ..
        } = &mut p.bundle.policies[0].nodes[0].operator
        {
            *required_fields = Some(vec![vec!["args".into(), "y".into()]]);
        }
        invalid(&p, "omits required path");
    }

    #[test]
    fn rejects_invalid_aggregate_temporal_and_stable_key_contracts() {
        invalid(
            &program(vec![
                scan("r"),
                LogicalOperator::Aggregate {
                    input: PlanNodeId(0),
                    group_keys: vec![],
                    aggregates: vec![LogicalAggregate {
                        slot: AggregateSlotId(0),
                        function: AggregateIr::Sum,
                        argument: None,
                    }],
                },
            ]),
            "requires an argument",
        );
        let empty = analyze(&program(vec![
            scan("r"),
            LogicalOperator::TemporalFilter {
                input: PlanNodeId(0),
                scope: LogicalTemporalScope::WithinSteps { steps: 0 },
            },
        ]))
        .unwrap();
        assert_eq!(
            empty.policies[0].nodes[1].properties.cardinality,
            CardinalityBound::Known(0)
        );
        invalid(
            &program(vec![
                scan("r"),
                LogicalOperator::Sort {
                    input: PlanNodeId(0),
                    keys: vec![LogicalSortKey {
                        direction: OrderDirectionIr::Asc,
                        key: LogicalSortKeyKind::Stable {
                            alias: "r".into(),
                            key: StableKeyIr::BindingPosition,
                        },
                    }],
                },
            ]),
            "relation kind",
        );
    }

    #[test]
    fn deterministic_serialization_and_compile_time_dependencies() {
        let mut p = bound_program(raw("x"));
        requirement(&mut p, boolean());
        let a = analyze(&p).unwrap();
        assert!(a.policies[0].requirements[0].dependencies.compile_time);
        assert!(!a.policies[0].nodes[0].properties.dependencies.compile_time);
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            serde_json::to_string(&analyze(&p).unwrap()).unwrap()
        );
    }

    #[test]
    fn uniqueness_is_stage_scoped_and_preserved_only_when_proven() {
        let p = program(vec![
            scan("r"),
            LogicalOperator::Filter {
                input: PlanNodeId(0),
                phase: FilterPhase::Where,
                predicate: boolean(),
            },
            LogicalOperator::Sort {
                input: PlanNodeId(1),
                keys: vec![LogicalSortKey {
                    key: LogicalSortKeyKind::Stable {
                        alias: "r".into(),
                        key: StableKeyIr::ToolCallId,
                    },
                    direction: OrderDirectionIr::Asc,
                }],
            },
            LogicalOperator::Limit {
                input: PlanNodeId(2),
                count: 3,
            },
            LogicalOperator::Aggregate {
                input: PlanNodeId(3),
                group_keys: vec![LogicalGroupKey {
                    slot: GroupSlotId(2),
                    expression: raw("x"),
                }],
                aggregates: vec![],
            },
            LogicalOperator::Project {
                input: PlanNodeId(4),
                expression: LogicalExpr::GroupSlot {
                    slot: GroupSlotId(2),
                },
            },
            scan("s"),
            LogicalOperator::Join {
                left: PlanNodeId(0),
                right: PlanNodeId(6),
                predicate: boolean(),
            },
        ]);
        let a = analyze(&p).unwrap();
        let nodes = &a.policies[0].nodes;
        assert!(!nodes[0].properties.uniqueness.is_empty());
        for node in &nodes[1..4] {
            assert_eq!(node.properties.uniqueness, nodes[0].properties.uniqueness);
        }
        assert_eq!(
            nodes[4].properties.uniqueness,
            vec![vec![UniqueKey::GroupSlot(GroupSlotId(2))]]
        );
        assert!(nodes[5].properties.uniqueness.is_empty());
        assert!(nodes[7].properties.uniqueness.is_empty());
    }

    #[test]
    fn projected_scan_checks_unreachable_consumers_and_implicit_fields() {
        let mut p = program(vec![
            scan("r"),
            LogicalOperator::Sort {
                input: PlanNodeId(0),
                keys: vec![LogicalSortKey {
                    direction: OrderDirectionIr::Asc,
                    key: LogicalSortKeyKind::Stable {
                        alias: "r".into(),
                        key: StableKeyIr::ToolCallId,
                    },
                }],
            },
        ]);
        if let LogicalOperator::Scan {
            required_fields, ..
        } = &mut p.bundle.policies[0].nodes[0].operator
        {
            *required_fields = Some(vec![vec!["args".into(), "x".into()]]);
        }
        invalid(&p, "omits required path");
        p.bundle.policies[0].nodes[1].operator = LogicalOperator::TemporalFilter {
            input: PlanNodeId(0),
            scope: LogicalTemporalScope::WithinSteps { steps: 0 },
        };
        invalid(&p, "omits required path");
        if let LogicalOperator::Scan {
            required_fields, ..
        } = &mut p.bundle.policies[0].nodes[0].operator
        {
            *required_fields = Some(vec![vec![]]);
        }
        analyze(&p).unwrap();
    }

    #[test]
    fn unused_bindings_are_validated_but_not_demanded() {
        let a = analyze(&bound_program(binary(
            BinaryOpIr::Divide,
            number(1),
            number(0),
        )))
        .unwrap();
        assert!(a.policies[0]
            .nodes
            .iter()
            .all(|node| !node.evaluation.required && node.demand.rows == RowDemand::None));
        assert!(a.policies[0].nodes[2].properties.may_error);
    }

    fn observed_input(rows: &[(i64, i64, bool)]) -> Input {
        let event = |step: u64, x: i64, y: i64, optional: bool, status| {
            let mut args = BTreeMap::from([
                ("x".into(), Value::number(x)),
                ("y".into(), Value::number(y)),
                ("flag".into(), Value::Boolean(x > y)),
                (
                    "dynamic".into(),
                    if optional {
                        Value::number(x)
                    } else {
                        Value::String("unknown".into())
                    },
                ),
                (
                    "nested".into(),
                    Value::record([("value", Value::number(x))]),
                ),
            ]);
            if optional {
                args.insert("optional".into(), Value::number(y));
            }
            Event {
                tool: "tool".into(),
                status,
                step,
                timestamp: step.into(),
                tool_call_id: format!("call-{step}"),
                payload: BTreeMap::from([
                    ("args".into(), Value::Record(args)),
                    (
                        "result".into(),
                        Value::record([("ok", Value::Boolean(true))]),
                    ),
                    (
                        "metadata".into(),
                        Value::record([
                            ("agent_id", Value::String("agent".into())),
                            ("run_id", Value::String("run".into())),
                        ]),
                    ),
                ]),
            }
        };
        Input {
            history: rows
                .iter()
                .enumerate()
                .map(|(i, &(x, y, optional))| {
                    event(i as u64 + 1, x, y, optional, EventStatus::Completed)
                })
                .collect(),
            event: event(rows.len() as u64 + 1, 0, 1, true, EventStatus::Proposed),
            environment: Value::record([("threshold", Value::number(5))]),
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(96))]
        #[test]
        fn generated_observations_never_contradict_totality(
            rows in prop::collection::vec((-8i64..9, -8i64..9, any::<bool>()), 0..12),
            choice in 0u8..10,
            count in 0u64..5,
        ) {
            let (expression, ty) = match choice {
                0 => (raw("x"), TypeIr::Number),
                1 => (raw("optional"), TypeIr::Number),
                2 => (raw("dynamic"), TypeIr::Any),
                3 => (binary(BinaryOpIr::Divide, raw("x"), raw("y")), TypeIr::Number),
                4 => (binary(BinaryOpIr::Divide, raw("x"), number(2)), TypeIr::Number),
                5 => (binary(BinaryOpIr::Add, raw("x"), path(PathRootIr::Environment, &["threshold"])), TypeIr::Number),
                6 => (binary(BinaryOpIr::And, raw("flag"), binary(BinaryOpIr::Eq, raw("x"), raw("y"))), TypeIr::Boolean),
                7 => (binary(BinaryOpIr::Eq, raw("optional"), number(0)), TypeIr::Boolean),
                8 => (LogicalExpr::Unary { op: UnaryOpIr::Exists, expression: Box::new(raw("optional")) }, TypeIr::Boolean),
                _ => (LogicalExpr::Unary { op: UnaryOpIr::Exists,
                    expression: Box::new(binary(BinaryOpIr::Add, raw("optional"), number(1))) }, TypeIr::Boolean),
            };
            let result_type = TypeIr::Array { items: Box::new(ty) };
            let mut p = program(vec![scan("r"),
                LogicalOperator::Filter { input: PlanNodeId(0), phase: FilterPhase::Where,
                    predicate: binary(BinaryOpIr::Gte, raw("x"), number(-4)) },
                LogicalOperator::Project { input: PlanNodeId(1), expression },
                LogicalOperator::Limit { input: PlanNodeId(2), count },
                LogicalOperator::Materialize { input: PlanNodeId(3), mode: MaterializeMode::Array, result_type: result_type.clone() },
            ]);
            binding(&mut p, "values", 4, result_type);
            let facts = analyze(&p).unwrap();
            let root = &facts.policies[0].nodes[4];
            let observed = evaluate_plan_binding(&p.bundle.policies[0], &observed_input(&rows), "values");
            match &observed.value {
                Err(Fault::Missing) => prop_assert!(root.properties.may_missing),
                Err(Fault::Error(_)) => prop_assert!(root.properties.may_error),
                Ok(_) => {},
            }
            if root.is_total() {
                prop_assert!(observed.value.is_ok(), "false totality: {:?}", observed.value);
                if let Ok(Value::Array(values)) = &observed.value {
                    prop_assert!(values.iter().all(|v| !matches!(v, Value::Missing)));
                }
            }
        }
    }
}
