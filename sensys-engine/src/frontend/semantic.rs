use super::ast::*;
use crate::span::SourceSpan;
use crate::logical_plan::ir::PathRootIr;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub use crate::diagnostic::SemanticError;

#[derive(Debug, Clone, PartialEq)]
pub enum SemanticType {
    String,
    Number,
    Boolean,
    Timestamp,
    Duration,
    Null,
    Any,
    Optional(Box<SemanticType>),
    Array(Box<SemanticType>),
    Object(BTreeMap<String, SemanticType>),
}

#[derive(Debug, Clone)]
pub struct SemanticModel {
    pub expression_types: HashMap<NodeId, SemanticType>,
    pub path_roots: HashMap<NodeId, PathRootIr>,
    pub binding_types: BTreeMap<(String, String), SemanticType>,
}

#[derive(Debug, Clone)]
pub struct ValidatedProgram {
    pub ast: ProgramAst,
    pub model: SemanticModel,
}

pub fn validate_sensys(ast: ProgramAst) -> Result<ValidatedProgram, SemanticError> {
    validate_sensys_all(ast).map_err(|mut errors| errors.remove(0))
}

/// Validates every declaration and policy, collecting the first error of each
/// (at most `MAX_ERRORS`).
pub fn validate_sensys_all(ast: ProgramAst) -> Result<ValidatedProgram, Vec<SemanticError>> {
    let (analyzer, mut errors) = Analyzer::new(&ast);
    match analyzer.validate(ast) {
        Ok(program) if errors.is_empty() => Ok(program),
        Ok(_) => Err(errors),
        Err(more) => {
            errors.extend(more);
            errors.truncate(super::parser::MAX_ERRORS);
            Err(errors)
        }
    }
}

#[derive(Clone)]
struct ToolType {
    args: SemanticType,
    result: SemanticType,
}

struct Analyzer {
    tools: BTreeMap<String, ToolType>,
    env: SemanticType,
    expression_types: HashMap<NodeId, SemanticType>,
    path_roots: HashMap<NodeId, PathRootIr>,
    binding_types: BTreeMap<(String, String), SemanticType>,
    /// Every `LET` of the policy being validated, in order.
    policy_lets: Vec<String>,
    /// Query aliases of the policy being validated, with their binding.
    policy_aliases: BTreeMap<String, String>,
}

#[derive(Default)]
struct Scope {
    event: Option<SemanticType>,
    aliases: BTreeMap<String, SemanticType>,
    bindings: BTreeMap<String, SemanticType>,
    variables: BTreeMap<String, SemanticType>,
}

impl Analyzer {
    /// The program's declarations, and every duplicate found among them.
    fn new(ast: &ProgramAst) -> (Self, Vec<SemanticError>) {
        let mut errors = Vec::new();
        let mut tools = BTreeMap::new();
        for tool in &ast.tools {
            if tools.contains_key(&tool.name) {
                errors.push(SemanticError::new(format!("duplicate tool `{}`", tool.name), tool.span));
                continue;
            }
            let args = fields_type(&tool.args).unwrap_or_else(|e| {
                errors.push(e);
                SemanticType::Object(BTreeMap::new())
            });
            let result = fields_type(&tool.result).unwrap_or_else(|e| {
                errors.push(e);
                SemanticType::Object(BTreeMap::new())
            });
            tools.insert(tool.name.clone(), ToolType { args, result });
        }
        let env = match &ast.env {
            Some(e) => fields_type(&e.fields).unwrap_or_else(|e| {
                errors.push(e);
                SemanticType::Object(BTreeMap::new())
            }),
            None => SemanticType::Object(BTreeMap::new()),
        };
        if let Some(agents) = &ast.agents {
            let mut seen = BTreeSet::new();
            for id in &agents.agent_ids {
                if !seen.insert(id) {
                    errors.push(SemanticError::new(format!("duplicate agent `{id}`"), agents.span));
                }
            }
        }
        let mut ids = BTreeSet::new();
        for p in &ast.policies {
            if !ids.insert(&p.id) {
                errors.push(SemanticError::new(format!("duplicate policy `{}`", p.id), p.span));
            }
        }
        let analyzer = Self {
            tools,
            env,
            expression_types: HashMap::new(),
            path_roots: HashMap::new(),
            binding_types: BTreeMap::new(),
            policy_lets: Vec::new(),
            policy_aliases: BTreeMap::new(),
        };
        (analyzer, errors)
    }

    /// Checks defaults and every policy; a policy stops at its first error.
    fn validate(mut self, ast: ProgramAst) -> Result<ValidatedProgram, Vec<SemanticError>> {
        let mut errors = Vec::new();
        if let Err(e) = self.validate_defaults(&ast) {
            errors.push(e);
        }
        for policy in &ast.policies {
            if let Err(e) = self.validate_policy(policy) {
                errors.push(e);
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(ValidatedProgram {
            ast,
            model: SemanticModel {
                expression_types: self.expression_types,
                path_roots: self.path_roots,
                binding_types: self.binding_types,
            },
        })
    }

    fn validate_defaults(&mut self, ast: &ProgramAst) -> Result<(), SemanticError> {
        let Some(env) = &ast.env else { return Ok(()) };
        for field in &env.fields {
            if let Some(default) = &field.default {
                if !is_constant(default) {
                    return Err(SemanticError::new(
                        "ENV defaults must be constant expressions",
                        default.span,
                    ));
                }
                let actual = self.expr(default, &mut Scope::default(), false, false)?;
                let expected = type_from_ast(&field.ty)?;
                if !compatible(&expected, &actual) {
                    return Err(type_error(&expected, &actual, default.span));
                }
            }
        }
        Ok(())
    }

    fn validate_policy(&mut self, policy: &PolicyAst) -> Result<(), SemanticError> {
        self.policy_lets = policy.bindings.iter().map(|b| b.name.clone()).collect();
        self.policy_aliases = policy
            .bindings
            .iter()
            .flat_map(|b| {
                let q = &b.query;
                std::iter::once(&q.from)
                    .chain(q.joins.iter().map(|j| &j.relation))
                    .map(move |r| (r.alias.clone(), b.name.clone()))
            })
            .collect();
        let tool = self
            .tools
            .get(&policy.trigger.tool)
            .cloned()
            .ok_or_else(|| {
                SemanticError::new(
                    format!("unknown trigger tool `{}`", policy.trigger.tool),
                    policy.trigger.span,
                )
                .maybe_help(crate::diagnostic::suggestion(
                    &policy.trigger.tool,
                    self.tools.keys().map(String::as_str),
                ))
            })?;
        let mut scope = Scope {
            event: Some(event_type(&tool, HistoricalStatusAst::Proposed)),
            ..Scope::default()
        };
        for filter in &policy.trigger.filters {
            self.expect_bool(filter, &mut scope, false)?;
        }
        let mut seen = BTreeSet::new();
        for binding in &policy.bindings {
            if matches!(binding.name.as_str(), "event" | "env") {
                return Err(SemanticError::new(
                    format!("binding name `{}` is reserved", binding.name),
                    binding.span,
                ));
            }
            if !seen.insert(binding.name.clone()) {
                return Err(SemanticError::new(
                    format!("duplicate binding `{}`", binding.name),
                    binding.span,
                ));
            }
            let ty = self.validate_query(&binding.query, &mut scope)?;
            scope.bindings.insert(binding.name.clone(), ty.clone());
            self.binding_types
                .insert((policy.id.clone(), binding.name.clone()), ty);
        }
        for requirement in &policy.requirements {
            self.expect_bool(requirement, &mut scope, false)?;
        }
        Ok(())
    }

    fn validate_query(
        &mut self,
        query: &QueryAst,
        outer: &mut Scope,
    ) -> Result<SemanticType, SemanticError> {
        let mut scope = Scope {
            event: outer.event.clone(),
            bindings: outer.bindings.clone(),
            ..Scope::default()
        };
        let (primary_type, primary_raw) = self.relation_type(&query.from, outer)?;
        if outer.bindings.contains_key(&query.from.alias) {
            return Err(SemanticError::new(
                format!(
                    "query alias `{}` conflicts with visible binding `{}`",
                    query.from.alias, query.from.alias
                ),
                query.from.span,
            ));
        }
        self.validate_temporal(query.from.temporal.as_ref(), primary_raw, &mut scope)?;
        scope.aliases.insert(query.from.alias.clone(), primary_type);
        let mut raw_count = usize::from(primary_raw);
        let mut aliases = BTreeSet::from([query.from.alias.clone()]);
        for join in &query.joins {
            if outer.bindings.contains_key(&join.relation.alias) {
                return Err(SemanticError::new(
                    format!(
                        "query alias `{}` conflicts with visible binding `{}`",
                        join.relation.alias, join.relation.alias
                    ),
                    join.relation.span,
                ));
            }
            if !aliases.insert(join.relation.alias.clone()) {
                return Err(SemanticError::new(
                    format!("duplicate query alias `{}`", join.relation.alias),
                    join.relation.span,
                ));
            }
            let (ty, raw) = self.relation_type(&join.relation, outer)?;
            raw_count += usize::from(raw);
            self.validate_temporal(join.relation.temporal.as_ref(), raw, &mut scope)?;
            scope.aliases.insert(join.relation.alias.clone(), ty);
            self.expect_bool(&join.on, &mut scope, false)?;
        }
        for filter in &query.filters {
            self.expect_bool(filter, &mut scope, false)?;
        }
        if query.temporal.is_some() && raw_count == 0 {
            return Err(SemanticError::new(
                "temporal scope requires at least one raw tool-event stream",
                query.span,
            ));
        }
        self.validate_temporal(query.temporal.as_ref(), raw_count > 0, &mut scope)?;
        for group in &query.group_by {
            if contains_aggregate(group) {
                return Err(SemanticError::new(
                    "GROUP BY cannot contain aggregates",
                    group.span,
                ));
            }
            self.expr(group, &mut scope, false, false)?;
        }
        for order in &query.order_by {
            let ty = self.expr(&order.expr, &mut scope, true, false)?;
            if !orderable(&ty) {
                return Err(SemanticError::new(
                    "ORDER BY expression is not orderable",
                    order.span,
                ));
            }
        }
        if let Some(having) = &query.having {
            self.expect_bool(having, &mut scope, true)?;
        }
        let selected = self.expr(&query.select.value, &mut scope, true, false)?;
        let has_aggregate = contains_aggregate(&query.select.value)
            || query.having.as_ref().is_some_and(contains_aggregate);
        match query.select.mode {
            SelectModeAst::Scalar if !has_aggregate || !query.group_by.is_empty() => {
                return Err(SemanticError::new(
                    "bare SELECT requires a global aggregate without GROUP BY",
                    query.select.span,
                ))
            }
            SelectModeAst::Latest => {
                if !primary_raw {
                    return Err(SemanticError::new(
                        "LATEST requires a raw primary FROM stream",
                        query.select.span,
                    ));
                }
                if !query.group_by.is_empty() || has_aggregate || !query.order_by.is_empty() {
                    return Err(SemanticError::new(
                        "LATEST cannot be grouped, aggregated, or combined with ORDER BY",
                        query.select.span,
                    ));
                }
            }
            SelectModeAst::Distinct if has_aggregate || !query.group_by.is_empty() => {
                return Err(SemanticError::new(
                    "DISTINCT cannot be grouped or aggregated",
                    query.select.span,
                ))
            }
            _ => {}
        }
        if query.having.is_some() && !has_aggregate && query.group_by.is_empty() {
            return Err(SemanticError::new(
                "HAVING requires aggregation or GROUP BY",
                query.span,
            ));
        }
        if has_aggregate && query.group_by.is_empty() && query.select.mode != SelectModeAst::Scalar
        {
            return Err(SemanticError::new(
                "a global aggregate requires bare SELECT",
                query.select.span,
            ));
        }
        if !query.group_by.is_empty()
            && !matches!(query.select.mode, SelectModeAst::All | SelectModeAst::First)
        {
            return Err(SemanticError::new(
                "grouped queries require SELECT ALL or SELECT FIRST",
                query.select.span,
            ));
        }
        if !query.group_by.is_empty() {
            let grouped = query
                .group_by
                .iter()
                .filter_map(simple_path)
                .collect::<BTreeSet<_>>();
            let mut free = BTreeSet::new();
            collect_free_paths(&query.select.value, false, &mut free);
            if let Some(h) = &query.having {
                collect_free_paths(h, false, &mut free);
            }
            for order in &query.order_by {
                collect_free_paths(&order.expr, false, &mut free);
            }
            if !free.is_subset(&grouped) {
                return Err(SemanticError::new(
                    "non-aggregate grouped expressions must be declared in GROUP BY",
                    query.select.span,
                ));
            }
        }
        let result = match query.select.mode {
            SelectModeAst::Scalar => selected,
            SelectModeAst::Latest | SelectModeAst::First => {
                SemanticType::Optional(Box::new(selected))
            }
            SelectModeAst::All | SelectModeAst::Distinct => SemanticType::Array(Box::new(selected)),
        };
        Ok(result)
    }

    fn relation_type(
        &self,
        relation: &RelationAst,
        outer: &Scope,
    ) -> Result<(SemanticType, bool), SemanticError> {
        match &relation.source {
            RelationSourceAst::ToolStream { tool, status } => {
                if *status == HistoricalStatusAst::Proposed {
                    return Err(SemanticError::new(
                        "historical queries cannot read PROPOSED events; use `event`",
                        relation.span,
                    ));
                }
                let tool_ty = self.tools.get(tool).ok_or_else(|| {
                    SemanticError::new(format!("unknown tool `{tool}`"), relation.span).maybe_help(
                        crate::diagnostic::suggestion(tool, self.tools.keys().map(String::as_str)),
                    )
                })?;
                Ok((event_type(tool_ty, *status), true))
            }
            RelationSourceAst::Binding { name } => {
                let ty = outer.bindings.get(name).ok_or_else(|| {
                    let error = SemanticError::new(
                        format!("unknown or forward binding `{name}`"),
                        relation.span,
                    );
                    if self.policy_lets.contains(name) {
                        error.help(format!("`{name}` is declared later; move its LET above this one"))
                    } else {
                        error.maybe_help(crate::diagnostic::suggestion(
                            name,
                            outer.bindings.keys().map(String::as_str),
                        ))
                    }
                })?;
                match base(ty) {
                    SemanticType::Array(item) => Ok(((**item).clone(), false)),
                    _ => Err(SemanticError::new(
                        format!("binding `{name}` is not relation-valued"),
                        relation.span,
                    )),
                }
            }
        }
    }

    fn validate_temporal(
        &mut self,
        temporal: Option<&TemporalScopeAst>,
        applies_to_raw_stream: bool,
        scope: &mut Scope,
    ) -> Result<(), SemanticError> {
        let Some(temporal) = temporal else {
            return Ok(());
        };
        if !applies_to_raw_stream {
            return Err(SemanticError::new(
                "a source-level temporal scope requires a raw tool-event stream",
                temporal.span(),
            ));
        }
        if let TemporalScopeAst::Before { anchor, .. } = temporal {
            if !is_event_step(anchor) {
                return Err(SemanticError::new(
                    "BEFORE anchor must be exactly `event.step`",
                    anchor.span,
                ));
            }
            self.expr(anchor, scope, false, false)?;
        }
        Ok(())
    }

    fn expect_bool(
        &mut self,
        expr: &ExprAst,
        scope: &mut Scope,
        aggregates: bool,
    ) -> Result<(), SemanticError> {
        let ty = self.expr(expr, scope, aggregates, false)?;
        if !matches!(base(&ty), SemanticType::Boolean | SemanticType::Any) {
            return Err(type_error(&SemanticType::Boolean, &ty, expr.span));
        }
        Ok(())
    }

    fn expr(
        &mut self,
        expr: &ExprAst,
        scope: &mut Scope,
        aggregates: bool,
        inside_aggregate: bool,
    ) -> Result<SemanticType, SemanticError> {
        let ty = match &expr.kind {
            ExprKindAst::Literal(v) => match v {
                LiteralAst::String(_) => SemanticType::String,
                LiteralAst::Number(_) | LiteralAst::Percentage(_) => SemanticType::Number,
                LiteralAst::Duration(_) => SemanticType::Duration,
                LiteralAst::Boolean(_) => SemanticType::Boolean,
                LiteralAst::Null => SemanticType::Null,
            },
            ExprKindAst::Path(parts) => self.path_type(expr.id, parts, scope, expr.span)?,
            ExprKindAst::Array(items) => {
                let mut item_ty = None;
                for item in items {
                    let ty = self.expr(item, scope, aggregates, inside_aggregate)?;
                    if let Some(existing) = &item_ty {
                        if !compatible(existing, &ty) {
                            return Err(type_error(existing, &ty, item.span));
                        }
                    } else {
                        item_ty = Some(ty);
                    }
                }
                SemanticType::Array(Box::new(item_ty.unwrap_or(SemanticType::Any)))
            }
            ExprKindAst::Record(fields) => {
                let mut map = BTreeMap::new();
                for (name, value) in fields {
                    if map.contains_key(name) {
                        return Err(SemanticError::new(
                            format!("duplicate record field `{name}`"),
                            value.span,
                        ));
                    }
                    map.insert(
                        name.clone(),
                        self.expr(value, scope, aggregates, inside_aggregate)?,
                    );
                }
                SemanticType::Object(map)
            }
            ExprKindAst::Unary { op, expr: inner } => {
                let inner_ty = self.expr(inner, scope, aggregates, inside_aggregate)?;
                match op {
                    UnaryOpAst::Not => {
                        require(&inner_ty, &SemanticType::Boolean, expr.span)?;
                        SemanticType::Boolean
                    }
                    UnaryOpAst::Negate | UnaryOpAst::Positive => {
                        require(&inner_ty, &SemanticType::Number, expr.span)?;
                        SemanticType::Number
                    }
                    UnaryOpAst::Exists | UnaryOpAst::NotExists => SemanticType::Boolean,
                }
            }
            ExprKindAst::Binary { op, left, right } => {
                let l = self.expr(left, scope, aggregates, inside_aggregate)?;
                let r = self.expr(right, scope, aggregates, inside_aggregate)?;
                binary_type(*op, &l, &r, expr.span)?
            }
            ExprKindAst::Aggregate { function, argument } => {
                if !aggregates {
                    return Err(SemanticError::new(
                        "aggregate is not allowed in this expression",
                        expr.span,
                    ));
                }
                if inside_aggregate {
                    return Err(SemanticError::new(
                        "nested aggregates are not allowed",
                        expr.span,
                    ));
                }
                match function {
                    AggregateAst::Count => {
                        if argument.is_some() {
                            return Err(SemanticError::new("COUNT takes no argument", expr.span));
                        }
                        SemanticType::Number
                    }
                    AggregateAst::Sum => {
                        let arg = argument.as_ref().ok_or_else(|| {
                            SemanticError::new("SUM requires an argument", expr.span)
                        })?;
                        let t = self.expr(arg, scope, false, true)?;
                        require(&t, &SemanticType::Number, arg.span)?;
                        SemanticType::Number
                    }
                    AggregateAst::Min | AggregateAst::Max => {
                        let arg = argument.as_ref().ok_or_else(|| {
                            SemanticError::new("MIN/MAX require an argument", expr.span)
                        })?;
                        let t = self.expr(arg, scope, false, true)?;
                        require(&t, &SemanticType::Number, arg.span)?;
                        SemanticType::Optional(Box::new(SemanticType::Number))
                    }
                }
            }
            ExprKindAst::CollectionQuantifier {
                variable,
                collection,
                predicate,
                ..
            } => {
                let collection_ty = self.expr(collection, scope, aggregates, inside_aggregate)?;
                let item = match base(&collection_ty) {
                    SemanticType::Array(item) => (**item).clone(),
                    _ => {
                        return Err(SemanticError::new(
                            "collection quantifier requires an array",
                            collection.span,
                        ))
                    }
                };
                if variable == "event"
                    || variable == "env"
                    || scope.variables.contains_key(variable)
                    || scope.aliases.contains_key(variable)
                    || scope.bindings.contains_key(variable)
                {
                    return Err(SemanticError::new(
                        format!("quantifier variable `{variable}` shadows an existing name"),
                        expr.span,
                    ));
                }
                scope.variables.insert(variable.clone(), item);
                self.expect_bool(predicate, scope, false)?;
                scope.variables.remove(variable);
                SemanticType::Boolean
            }
        };
        self.expression_types.insert(expr.id, ty.clone());
        Ok(ty)
    }

    fn path_type(
        &mut self,
        id: NodeId,
        parts: &[String],
        scope: &Scope,
        span: SourceSpan,
    ) -> Result<SemanticType, SemanticError> {
        let Some(root) = parts.first() else {
            return Err(SemanticError::new("empty path", span));
        };
        let (mut ty, root_ir) = if root == "event" {
            (
                scope
                    .event
                    .clone()
                    .ok_or_else(|| SemanticError::new("`event` is unavailable", span))?,
                PathRootIr::Event,
            )
        } else if root == "env" {
            (self.env.clone(), PathRootIr::Environment)
        } else if let Some(t) = scope.aliases.get(root) {
            (t.clone(), PathRootIr::Alias(root.clone()))
        } else if let Some(t) = scope.bindings.get(root) {
            (t.clone(), PathRootIr::Binding(root.clone()))
        } else if let Some(t) = scope.variables.get(root) {
            (t.clone(), PathRootIr::Variable(root.clone()))
        } else {
            return Err(self.unknown_root(root, scope, span));
        };
        for (i, segment) in parts.iter().enumerate().skip(1) {
            let was_optional = matches!(ty, SemanticType::Optional(_));
            let current = base(&ty);
            ty = match current {
                SemanticType::Object(fields) => fields.get(segment).cloned().ok_or_else(|| {
                    SemanticError::new(
                        format!("unknown field `{segment}` in `{}`", parts[..i].join(".")),
                        span,
                    )
                    .maybe_help(crate::diagnostic::suggestion(segment, fields.keys().map(String::as_str)))
                })?,
                SemanticType::Any => SemanticType::Any,
                _ => {
                    return Err(SemanticError::new(
                        format!("cannot access `{segment}` on {}", display_type(current)),
                        span,
                    ))
                }
            };
            if was_optional {
                ty = SemanticType::Optional(Box::new(ty));
            }
        }
        self.path_roots.insert(id, root_ir);
        Ok(ty)
    }
}

impl Analyzer {
    /// `unknown name`, explaining aliases used outside their query and
    /// bindings used before their LET, else suggesting a visible name.
    fn unknown_root(&self, root: &str, scope: &Scope, span: SourceSpan) -> SemanticError {
        let error = SemanticError::new(format!("unknown name `{root}`"), span);
        if let Some(binding) = self.policy_aliases.get(root) {
            return error.help(format!(
                "`{root}` is an alias of the query for `{binding}`; it is only visible inside that query"
            ));
        }
        if self.policy_lets.iter().any(|l| l == root) {
            return error.help(format!("`{root}` is declared later; move its LET above this use"));
        }
        let mut visible: Vec<&str> = vec!["env"];
        if scope.event.is_some() {
            visible.push("event");
        }
        visible.extend(scope.aliases.keys().map(String::as_str));
        visible.extend(scope.bindings.keys().map(String::as_str));
        visible.extend(scope.variables.keys().map(String::as_str));
        error.maybe_help(crate::diagnostic::suggestion(root, visible))
    }
}

fn fields_type(fields: &[FieldDeclAst]) -> Result<SemanticType, SemanticError> {
    let mut map = BTreeMap::new();
    for field in fields {
        if map.contains_key(&field.name) {
            return Err(SemanticError::new(
                format!("duplicate field `{}`", field.name),
                field.span,
            ));
        }
        let mut ty = type_from_ast(&field.ty)?;
        if field.optional {
            ty = SemanticType::Optional(Box::new(ty));
        }
        map.insert(field.name.clone(), ty);
    }
    Ok(SemanticType::Object(map))
}
fn type_from_ast(ty: &TypeAst) -> Result<SemanticType, SemanticError> {
    Ok(match ty {
        TypeAst::String(_) => SemanticType::String,
        TypeAst::Number(_) => SemanticType::Number,
        TypeAst::Boolean(_) => SemanticType::Boolean,
        TypeAst::Timestamp(_) => SemanticType::Timestamp,
        TypeAst::Duration(_) => SemanticType::Duration,
        TypeAst::Null(_) => SemanticType::Null,
        TypeAst::Any(_) => SemanticType::Any,
        TypeAst::Array(t, _) => SemanticType::Array(Box::new(type_from_ast(t)?)),
        TypeAst::Object(f, _) => fields_type(f)?,
    })
}
fn event_type(tool: &ToolType, status: HistoricalStatusAst) -> SemanticType {
    let mut fields = BTreeMap::new();
    fields.insert("tool_call_id".into(), SemanticType::String);
    fields.insert("step".into(), SemanticType::Number);
    fields.insert("args".into(), tool.args.clone());
    let mut meta = BTreeMap::new();
    meta.insert("agent_id".into(), SemanticType::String);
    meta.insert("run_id".into(), SemanticType::String);
    meta.insert("timestamp".into(), SemanticType::Timestamp);
    fields.insert("metadata".into(), SemanticType::Object(meta));
    match status {
        HistoricalStatusAst::Completed => {
            fields.insert("result".into(), tool.result.clone());
        }
        HistoricalStatusAst::Failed => {
            fields.insert(
                "error".into(),
                SemanticType::Optional(Box::new(SemanticType::Any)),
            );
        }
        HistoricalStatusAst::Proposed => {}
    }
    SemanticType::Object(fields)
}
fn base(ty: &SemanticType) -> &SemanticType {
    if let SemanticType::Optional(inner) = ty {
        base(inner)
    } else {
        ty
    }
}
fn compatible(a: &SemanticType, b: &SemanticType) -> bool {
    matches!(
        (base(a), base(b)),
        (SemanticType::Any, _) | (_, SemanticType::Any)
    ) || base(a) == base(b)
}
fn require(
    actual: &SemanticType,
    expected: &SemanticType,
    span: SourceSpan,
) -> Result<(), SemanticError> {
    if compatible(actual, expected) {
        Ok(())
    } else {
        Err(type_error(expected, actual, span))
    }
}
fn type_error(expected: &SemanticType, actual: &SemanticType, span: SourceSpan) -> SemanticError {
    SemanticError::new(
        format!(
            "expected {}, got {}",
            display_type(expected),
            display_type(actual)
        ),
        span,
    )
}
fn display_type(t: &SemanticType) -> String {
    match t {
        SemanticType::String => "string".into(),
        SemanticType::Number => "number".into(),
        SemanticType::Boolean => "boolean".into(),
        SemanticType::Timestamp => "timestamp".into(),
        SemanticType::Duration => "duration".into(),
        SemanticType::Null => "null".into(),
        SemanticType::Any => "any".into(),
        SemanticType::Optional(x) => format!("optional<{}>", display_type(x)),
        SemanticType::Array(x) => format!("array<{}>", display_type(x)),
        SemanticType::Object(_) => "object".into(),
    }
}
fn orderable(t: &SemanticType) -> bool {
    matches!(
        base(t),
        SemanticType::Number
            | SemanticType::Timestamp
            | SemanticType::Duration
            | SemanticType::String
            | SemanticType::Any
    )
}
fn binary_type(
    op: BinaryOpAst,
    l: &SemanticType,
    r: &SemanticType,
    span: SourceSpan,
) -> Result<SemanticType, SemanticError> {
    use BinaryOpAst::*;
    match op {
        And | Or => {
            require(l, &SemanticType::Boolean, span)?;
            require(r, &SemanticType::Boolean, span)?;
            Ok(SemanticType::Boolean)
        }
        Eq | Neq => {
            if compatible(l, r)
                || matches!(base(l), SemanticType::Null)
                || matches!(base(r), SemanticType::Null)
            {
                Ok(SemanticType::Boolean)
            } else {
                Err(type_error(l, r, span))
            }
        }
        Gt | Gte | Lt | Lte => {
            if compatible(l, r) && orderable(l) {
                Ok(SemanticType::Boolean)
            } else {
                Err(SemanticError::new(
                    "ordering requires compatible ordered values",
                    span,
                ))
            }
        }
        In | NotIn => match base(r) {
            SemanticType::Array(item) if compatible(l, item) => Ok(SemanticType::Boolean),
            _ => Err(SemanticError::new(
                "IN requires a compatible array on the right",
                span,
            )),
        },
        Add => match (base(l), base(r)) {
            (SemanticType::Number, SemanticType::Number) => Ok(SemanticType::Number),
            (SemanticType::Timestamp, SemanticType::Duration)
            | (SemanticType::Duration, SemanticType::Timestamp) => Ok(SemanticType::Timestamp),
            (SemanticType::Duration, SemanticType::Duration) => Ok(SemanticType::Duration),
            _ => Err(SemanticError::new("invalid operands for +", span)),
        },
        Subtract => match (base(l), base(r)) {
            (SemanticType::Number, SemanticType::Number) => Ok(SemanticType::Number),
            (SemanticType::Timestamp, SemanticType::Timestamp) => Ok(SemanticType::Duration),
            (SemanticType::Timestamp, SemanticType::Duration) => Ok(SemanticType::Timestamp),
            (SemanticType::Duration, SemanticType::Duration) => Ok(SemanticType::Duration),
            _ => Err(SemanticError::new("invalid operands for -", span)),
        },
        Multiply | Divide => {
            require(l, &SemanticType::Number, span)?;
            require(r, &SemanticType::Number, span)?;
            Ok(SemanticType::Number)
        }
    }
}
fn is_constant(e: &ExprAst) -> bool {
    match &e.kind {
        ExprKindAst::Literal(_) => true,
        ExprKindAst::Array(v) => v.iter().all(is_constant),
        ExprKindAst::Record(v) => v.iter().all(|(_, x)| is_constant(x)),
        ExprKindAst::Unary { expr, .. } => is_constant(expr),
        ExprKindAst::Binary { left, right, .. } => is_constant(left) && is_constant(right),
        _ => false,
    }
}
fn contains_aggregate(e: &ExprAst) -> bool {
    match &e.kind {
        ExprKindAst::Aggregate { .. } => true,
        ExprKindAst::Array(v) => v.iter().any(contains_aggregate),
        ExprKindAst::Record(v) => v.iter().any(|(_, x)| contains_aggregate(x)),
        ExprKindAst::Unary { expr, .. } => contains_aggregate(expr),
        ExprKindAst::Binary { left, right, .. } => {
            contains_aggregate(left) || contains_aggregate(right)
        }
        ExprKindAst::CollectionQuantifier {
            collection,
            predicate,
            ..
        } => contains_aggregate(collection) || contains_aggregate(predicate),
        _ => false,
    }
}
fn simple_path(e: &ExprAst) -> Option<String> {
    if let ExprKindAst::Path(p) = &e.kind {
        Some(p.join("."))
    } else {
        None
    }
}
fn is_event_step(e: &ExprAst) -> bool {
    matches!(&e.kind, ExprKindAst::Path(parts) if parts == &["event".to_string(), "step".to_string()])
}
fn collect_free_paths(e: &ExprAst, in_agg: bool, out: &mut BTreeSet<String>) {
    match &e.kind {
        ExprKindAst::Path(p) if !in_agg => {
            out.insert(p.join("."));
        }
        ExprKindAst::Aggregate {
            argument: Some(a), ..
        } => collect_free_paths(a, true, out),
        ExprKindAst::Aggregate { argument: None, .. } => {}
        ExprKindAst::Array(v) => {
            for x in v {
                collect_free_paths(x, in_agg, out)
            }
        }
        ExprKindAst::Record(v) => {
            for (_, x) in v {
                collect_free_paths(x, in_agg, out)
            }
        }
        ExprKindAst::Unary { expr, .. } => collect_free_paths(expr, in_agg, out),
        ExprKindAst::Binary { left, right, .. } => {
            collect_free_paths(left, in_agg, out);
            collect_free_paths(right, in_agg, out)
        }
        ExprKindAst::CollectionQuantifier {
            collection,
            predicate,
            ..
        } => {
            collect_free_paths(collection, in_agg, out);
            collect_free_paths(predicate, in_agg, out)
        }
        _ => {}
    }
}
