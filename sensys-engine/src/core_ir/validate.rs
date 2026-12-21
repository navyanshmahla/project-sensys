//! Static validation of a core program against a registry.
//!
//! `validate` checks structure: every name resolves (event kinds, outputs,
//! lets, aliases, slots, variables, extensions), lets only read earlier
//! lets, and query graphs are well formed. Values are checked by the
//! extension that owns them. A structurally valid program always evaluates.
//!
//! `validate_schema` also checks that paths exist in the declared schemas.
//! An unknown field is not a structural error (it reads as MISSING), but a
//! front end should reject it: it is almost always a typo.

use super::ext::Registry;
use super::ir::*;
use crate::core_ir::value::literal;
use crate::core_ir::ir::{FieldSchemaIr, LiteralIr, TypeIr};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidationError {
    pub rule: Option<String>,
    pub message: String,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.rule {
            Some(rule) => write!(f, "rule `{rule}`: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

pub(crate) fn validate(
    program: &CoreProgram,
    registry: &Registry,
) -> Result<(), Vec<ValidationError>> {
    run(program, registry, false)
}

pub(crate) fn validate_schema(
    program: &CoreProgram,
    registry: &Registry,
) -> Result<(), Vec<ValidationError>> {
    run(program, registry, true)
}

fn run(
    program: &CoreProgram,
    registry: &Registry,
    paths: bool,
) -> Result<(), Vec<ValidationError>> {
    let mut v = Validator {
        program,
        registry,
        errors: Vec::new(),
        rule: None,
        kinds: BTreeMap::new(),
        paths,
    };
    v.program();
    if v.errors.is_empty() {
        Ok(())
    } else {
        Err(v.errors)
    }
}

/// The extensions a program uses, as `requires` should list them. Names the
/// registry does not know are left out (validation reports them).
pub(crate) fn used_extensions(program: &CoreProgram, registry: &Registry) -> Vec<ExtRef> {
    let mut used = BTreeSet::new();
    for (kind, name) in uses(program) {
        if let Some(r) = registry.reference(kind, &name) {
            used.insert(r);
        }
    }
    used.into_iter().collect()
}

fn uses(program: &CoreProgram) -> BTreeSet<(ExtKind, String)> {
    let mut used = BTreeSet::new();
    for output in &program.outputs {
        used.insert((ExtKind::Output, output.kind.clone()));
    }
    for rule in &program.rules {
        for node in &rule.nodes {
            if let Op::Aggregate { aggregates, .. } = &node.op {
                for a in aggregates {
                    used.insert((ExtKind::Aggregate, a.function.clone()));
                }
            }
        }
        for expr in rule.exprs() {
            expr.walk(&mut |e| {
                if let CoreExpr::Call { function, .. } = e {
                    used.insert((ExtKind::Function, function.clone()));
                }
            });
        }
    }
    used
}

/// The fields of events of `kind`, narrowed to a variant when `matching`
/// fixes the kind's key. `None` for an undeclared kind or variant.
pub(crate) fn event_fields(
    program: &CoreProgram,
    kind: &str,
    matching: &[FieldMatch],
) -> Option<Vec<FieldSchemaIr>> {
    let decl = program.event_kinds.iter().find(|k| k.name == kind)?;
    decl.row_fields(decl.matched(matching))
}

/// What an alias is bound to.
#[derive(Clone)]
enum AliasSource {
    Event(TypeIr),
    LetRow(TypeIr),
}

impl AliasSource {
    fn ty(&self) -> &TypeIr {
        match self {
            Self::Event(t) | Self::LetRow(t) => t,
        }
    }
}

/// What expressions at a node may refer to.
#[derive(Clone, Default)]
struct Scope {
    aliases: BTreeMap<String, AliasSource>,
    groups: BTreeSet<u32>,
    aggregates: BTreeSet<u32>,
    projected: bool,
}

struct Validator<'a> {
    program: &'a CoreProgram,
    registry: &'a Registry,
    errors: Vec<ValidationError>,
    rule: Option<String>,
    kinds: BTreeMap<&'a str, &'a EventKindDecl>,
    /// Whether to check paths against schemas.
    paths: bool,
}

/// Per-rule context while checking expressions.
struct RuleCtx<'a> {
    rule: &'a Rule,
    event: TypeIr,
    /// Lets visible here: all of them at the top level, only earlier ones
    /// inside a let's query.
    visible: BTreeSet<&'a str>,
    nodes: BTreeMap<NodeId, &'a Op>,
    scopes: BTreeMap<NodeId, Option<Scope>>,
}

impl<'a> Validator<'a> {
    fn error(&mut self, message: impl Into<String>) {
        self.errors.push(ValidationError {
            rule: self.rule.clone(),
            message: message.into(),
        });
    }

    fn program(&mut self) {
        let p = self.program;
        if p.version != CORE_IR_VERSION {
            self.error(format!(
                "core IR version {} is not {CORE_IR_VERSION}",
                p.version
            ));
        }
        for kind in &p.event_kinds {
            if self.kinds.insert(&kind.name, kind).is_some() {
                self.error(format!("event kind `{}` declared twice", kind.name));
            }
            if !kind.variants.is_empty() && kind.key.is_none() {
                self.error(format!(
                    "event kind `{}` has variants but no key",
                    kind.name
                ));
            }
            let mut keys = BTreeSet::new();
            for variant in &kind.variants {
                if !keys.insert(&variant.key) {
                    self.error(format!(
                        "event kind `{}` has variant `{}` twice",
                        kind.name, variant.key
                    ));
                }
            }
        }
        self.extensions();
        let mut outputs = BTreeSet::new();
        for output in &p.outputs {
            if !outputs.insert(output.name.as_str()) {
                self.error(format!("output `{}` declared twice", output.name));
            }
            self.output_value(&output.name, &output.default, "default");
            for (kind, value) in &output.defaults {
                if !self.kinds.contains_key(kind.as_str()) {
                    self.error(format!(
                        "output `{}` has a default for unknown event kind `{kind}`",
                        output.name
                    ));
                }
                self.output_value(&output.name, value, "default");
            }
        }
        for (name, value) in &p.runtime.malformed {
            self.output_value(name, value, "malformed value");
        }
        let mut questions = BTreeSet::new();
        for judgment in &p.judgments {
            if !questions.insert(judgment.name.as_str()) {
                self.error(format!("judgment `{}` declared twice", judgment.name));
            }
            if judgment.question.trim().is_empty() {
                self.error(format!("judgment `{}` has no question", judgment.name));
            }
            if judgment.system.as_ref().is_some_and(|system| system.trim().is_empty()) {
                self.error(format!("judgment `{}` has an empty system prompt", judgment.name));
            }
        }
        let mut ids = BTreeSet::new();
        for rule in &p.rules {
            self.rule = Some(rule.id.clone());
            if !ids.insert(rule.id.as_str()) {
                self.error("rule declared twice");
            }
            self.rule_body(rule);
        }
        self.rule = None;
    }

    fn extensions(&mut self) {
        let mut listed = BTreeSet::new();
        for r in &self.program.requires {
            if !listed.insert((r.kind, r.name.clone())) {
                self.error(format!("requires lists `{}` twice", r.name));
            }
            match self.registry.version(r.kind, &r.name) {
                None => self.error(format!(
                    "requires unknown {} `{}`",
                    kind_name(r.kind),
                    r.name
                )),
                Some(v) if v != r.version => self.error(format!(
                    "requires {} `{}` version {}, but version {v} is registered",
                    kind_name(r.kind),
                    r.name,
                    r.version
                )),
                Some(_) => {}
            }
        }
        for (kind, name) in uses(self.program) {
            if self.registry.version(kind, &name).is_none() {
                self.error(format!("unknown {} `{name}`", kind_name(kind)));
            } else if !listed.contains(&(kind, name.clone())) {
                self.error(format!(
                    "{} `{name}` is used but not listed in requires",
                    kind_name(kind)
                ));
            }
        }
    }

    /// A value given for output `name`, checked by the output's kind.
    fn output_value(&mut self, name: &str, value: &LiteralIr, what: &str) {
        let Some(output) = self.program.outputs.iter().find(|o| o.name == name) else {
            self.error(format!("{what} for unknown output `{name}`"));
            return;
        };
        let Some(kind) = self.registry.output(&output.kind) else {
            return; // reported as an unknown output kind
        };
        let checked = literal(value)
            .map_err(|_| "invalid literal".to_string())
            .and_then(|v| kind.validate(&v));
        if let Err(message) = checked {
            self.error(format!("{what} of output `{name}`: {message}"));
        }
    }

    fn rule_body(&mut self, rule: &'a Rule) {
        if self.program.outputs.iter().all(|o| o.name != rule.emit) {
            self.error(format!("emits to unknown output `{}`", rule.emit));
        } else {
            for (what, value) in [
                ("pass", &rule.case.pass),
                ("fail", &rule.case.fail),
                ("missing", &rule.case.missing),
                ("error", &rule.case.error),
            ] {
                self.output_value(&rule.emit, value, &format!("case {what}"));
            }
        }

        let event = self.event_type(&rule.trigger.kind, &rule.trigger.matching, "trigger");
        let mut nodes = BTreeMap::new();
        for node in &rule.nodes {
            if nodes.insert(node.id, &node.op).is_some() {
                self.error(format!("node {} declared twice", node.id.0));
            }
        }
        let mut ctx = RuleCtx {
            rule,
            event,
            visible: BTreeSet::new(),
            nodes,
            scopes: BTreeMap::new(),
        };

        let mut names = BTreeSet::new();
        for l in &rule.lets {
            if !names.insert(l.name.as_str()) {
                self.error(format!("let `{}` declared twice", l.name));
            }
        }
        // Each let's query sees only the lets before it.
        for l in &rule.lets {
            match ctx.nodes.get(&l.root) {
                None => self.error(format!(
                    "let `{}` has unknown root node {}",
                    l.name, l.root.0
                )),
                Some(Op::Materialize { .. }) => {
                    self.scope(&mut ctx, l.root, &mut Vec::new());
                }
                Some(_) => self.error(format!("let `{}` root must be a materialize", l.name)),
            }
            ctx.visible.insert(&l.name);
        }
        // Nodes no let reaches are still checked, with every let visible.
        for id in ctx.nodes.keys().copied().collect::<Vec<_>>() {
            self.scope(&mut ctx, id, &mut Vec::new());
        }

        let top = Scope::default();
        for expr in rule.trigger.filters.iter().chain(&rule.check) {
            self.expr(&ctx, &top, &BTreeSet::new(), expr);
        }
    }

    /// The type of events of `kind`, narrowed to a variant when `matching`
    /// fixes the key.
    fn event_type(&mut self, kind: &str, matching: &[FieldMatch], what: &str) -> TypeIr {
        let Some(decl) = self.kinds.get(kind).copied() else {
            self.error(format!("{what} uses unknown event kind `{kind}`"));
            return TypeIr::Any;
        };
        let variant = decl.matched(matching);
        let fields = decl.row_fields(variant).unwrap_or_else(|| {
            let variant = variant.unwrap_or_default();
            self.error(format!("event kind `{kind}` has no variant `{variant}`"));
            decl.fields.clone()
        });
        let ty = TypeIr::Object { fields };
        for m in matching {
            self.path(&ty, &m.path, format!("{what} match on `{kind}`"));
        }
        ty
    }

    /// The scope a node produces, checking it and everything below once.
    fn scope(
        &mut self,
        ctx: &mut RuleCtx<'a>,
        id: NodeId,
        stack: &mut Vec<NodeId>,
    ) -> Option<Scope> {
        if let Some(done) = ctx.scopes.get(&id) {
            return done.clone();
        }
        if stack.contains(&id) {
            self.error(format!("node {} is part of a cycle", id.0));
            return None;
        }
        let Some(op) = ctx.nodes.get(&id).copied() else {
            self.error(format!("unknown node {}", id.0));
            return None;
        };
        stack.push(id);
        let inputs: Vec<Option<Scope>> = op
            .inputs()
            .into_iter()
            .map(|i| self.scope(ctx, i, stack))
            .collect();
        stack.pop();
        let scope = self.op(ctx, op, inputs);
        ctx.scopes.insert(id, scope.clone());
        scope
    }

    fn op(&mut self, ctx: &RuleCtx<'a>, op: &'a Op, inputs: Vec<Option<Scope>>) -> Option<Scope> {
        let no_vars = BTreeSet::new();
        let input = || inputs.first().cloned().flatten();
        Some(match op {
            Op::Scan {
                kind,
                alias,
                matching,
                window,
            } => {
                let ty = self.event_type(kind, matching, "scan");
                if let Some(Window::Before { anchor }) = window {
                    self.expr(ctx, &Scope::default(), &no_vars, anchor);
                }
                Scope {
                    aliases: BTreeMap::from([(alias.clone(), AliasSource::Event(ty))]),
                    ..Scope::default()
                }
            }
            Op::LetRef { name, alias } => {
                let row = match ctx.rule.lets.iter().find(|l| &l.name == name) {
                    None => {
                        self.error(format!("unknown let `{name}`"));
                        TypeIr::Any
                    }
                    Some(_) if !ctx.visible.contains(name.as_str()) => {
                        self.error(format!("let `{name}` is read before it is declared"));
                        TypeIr::Any
                    }
                    Some(Let {
                        result_type: TypeIr::Array { items },
                        ..
                    }) => items.as_ref().clone(),
                    Some(_) => {
                        self.error(format!("let `{name}` is not an array, so it has no rows"));
                        TypeIr::Any
                    }
                };
                Scope {
                    aliases: BTreeMap::from([(alias.clone(), AliasSource::LetRow(row))]),
                    ..Scope::default()
                }
            }
            Op::Join { predicate, .. } => {
                let (Some(left), Some(right)) = (inputs[0].clone(), inputs[1].clone()) else {
                    return None;
                };
                let mut joined = left;
                for (alias, source) in right.aliases {
                    if joined.aliases.insert(alias.clone(), source).is_some() {
                        self.error(format!("alias `{alias}` bound twice in a join"));
                    }
                }
                joined.groups.extend(right.groups);
                joined.aggregates.extend(right.aggregates);
                self.expr(ctx, &joined, &no_vars, predicate);
                joined
            }
            Op::Filter { predicate, .. } => {
                let scope = input()?;
                self.expr(ctx, &scope, &no_vars, predicate);
                scope
            }
            Op::Aggregate {
                keys, aggregates, ..
            } => {
                let scope = input()?;
                let mut out = Scope::default();
                for key in keys {
                    self.expr(ctx, &scope, &no_vars, &key.expr);
                    if !out.groups.insert(key.slot) {
                        self.error(format!("group slot {} used twice", key.slot));
                    }
                }
                for call in aggregates {
                    if let Some(argument) = &call.argument {
                        self.expr(ctx, &scope, &no_vars, argument);
                    }
                    if !out.aggregates.insert(call.slot) {
                        self.error(format!("aggregate slot {} used twice", call.slot));
                    }
                }
                out
            }
            Op::Sort { keys, .. } | Op::TopK { keys, .. } => {
                let scope = input()?;
                for key in keys {
                    match &key.key {
                        SortKeyKind::Expr { expr } => self.expr(ctx, &scope, &no_vars, expr),
                        SortKeyKind::EventStep { alias } | SortKeyKind::EventId { alias } => {
                            if !matches!(scope.aliases.get(alias), Some(AliasSource::Event(_))) {
                                self.error(format!(
                                    "sort key needs `{alias}` to be an event alias"
                                ));
                            }
                        }
                        SortKeyKind::Position { alias } => {
                            if !matches!(scope.aliases.get(alias), Some(AliasSource::LetRow(_))) {
                                self.error(format!(
                                    "sort key needs `{alias}` to be a let row alias"
                                ));
                            }
                        }
                    }
                }
                scope
            }
            Op::Limit { .. } => input()?,
            Op::Project { expr, .. } => {
                let mut scope = input()?;
                self.expr(ctx, &scope, &no_vars, expr);
                scope.projected = true;
                scope
            }
            Op::Distinct { .. } | Op::Materialize { .. } => {
                let scope = input()?;
                if !scope.projected {
                    self.error("distinct and materialize need a projection below them");
                }
                scope
            }
        })
    }

    fn expr(&mut self, ctx: &RuleCtx<'a>, scope: &Scope, vars: &BTreeSet<String>, expr: &CoreExpr) {
        match expr {
            CoreExpr::Path { root, segments } => match root {
                PathRoot::Event => self.path(&ctx.event, segments, "event".into()),
                PathRoot::Environment => {
                    let env = TypeIr::Object {
                        fields: self.program.environment.clone(),
                    };
                    self.path(&env, segments, "env".into());
                }
                PathRoot::Alias(name) => match scope.aliases.get(name) {
                    Some(source) => self.path(&source.ty().clone(), segments, name.clone()),
                    None => self.error(format!("unknown alias `{name}`")),
                },
                PathRoot::Let(name) => match ctx.rule.lets.iter().find(|l| &l.name == name) {
                    None => self.error(format!("unknown let `{name}`")),
                    Some(_) if !ctx.visible.contains(name.as_str()) => {
                        self.error(format!("let `{name}` is read before it is declared"));
                    }
                    Some(l) => self.path(&l.result_type, segments, name.clone()),
                },
                PathRoot::Variable(name) => {
                    if !vars.contains(name) {
                        self.error(format!("unknown variable `{name}`"));
                    }
                }
            },
            CoreExpr::GroupKey { slot } => {
                if !scope.groups.contains(slot) {
                    self.error(format!("unknown group slot {slot}"));
                }
            }
            CoreExpr::AggregateValue { slot } => {
                if !scope.aggregates.contains(slot) {
                    self.error(format!("unknown aggregate slot {slot}"));
                }
            }
            CoreExpr::Call { function, args } => {
                if let Some(f) = self.registry.function(function) {
                    if !f.arity().contains(&args.len()) {
                        self.error(format!(
                            "`{function}` takes {}..={} arguments, got {}",
                            f.arity().start(),
                            f.arity().end(),
                            args.len()
                        ));
                    } else if let Err(message) = f.check(args) {
                        self.error(message);
                    }
                }
                for arg in args {
                    self.expr(ctx, scope, vars, arg);
                }
            }
            CoreExpr::Quantifier {
                variable,
                collection,
                predicate,
                ..
            } => {
                self.expr(ctx, scope, vars, collection);
                let mut inner = vars.clone();
                inner.insert(variable.clone());
                self.expr(ctx, scope, &inner, predicate);
            }
            other => {
                for child in other.children() {
                    self.expr(ctx, scope, vars, child);
                }
            }
        }
    }

    /// Field names along `segments` must exist where the type is a record.
    /// `any`, arrays and scalars are not looked into.
    fn path(&mut self, ty: &TypeIr, segments: &[String], mut at: String) {
        if !self.paths {
            return;
        }
        let mut ty = ty;
        for segment in segments {
            while let TypeIr::Optional { inner } = ty {
                ty = inner;
            }
            let TypeIr::Object { fields } = ty else {
                return;
            };
            match fields.iter().find(|f: &&FieldSchemaIr| &f.name == segment) {
                Some(field) => ty = &field.ty,
                None => {
                    self.error(format!("unknown field `{segment}` in `{at}`"));
                    return;
                }
            }
            at = format!("{at}.{segment}");
        }
    }
}

fn kind_name(kind: ExtKind) -> &'static str {
    match kind {
        ExtKind::Output => "output kind",
        ExtKind::Aggregate => "aggregate",
        ExtKind::Function => "function",
    }
}
