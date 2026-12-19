use super::ast::*;
use crate::span::SourceSpan;
use crate::diagnostic::ParseError;
use crate::lexer::{lex_sensys, Token, TokenKind};

/// Most errors one parse reports before giving up.
pub const MAX_ERRORS: usize = 20;

pub fn parse_sensys(source: &str) -> Result<ProgramAst, ParseError> {
    parse_sensys_all(source).map_err(|mut errors| errors.remove(0))
}

/// Parses, recovering after an error at the next top-level declaration
/// (`TOOL`, `ENV`, `AGENTS`, `RUNTIME` or `POLICY` at the start of a line), so
/// one run reports an error in each broken declaration (at most `MAX_ERRORS`).
pub fn parse_sensys_all(source: &str) -> Result<ProgramAst, Vec<ParseError>> {
    let tokens = lex_sensys(source)
        .map_err(|e| vec![ParseError { message: e.message, span: e.span, hints: e.hints }])?;
    Parser::new(tokens).parse_program()
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
    next_node: u32,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            index: 0,
            next_node: 0,
        }
    }

    /// `SENSYS <version>`: the keyword must be uppercase and the version supported.
    fn parse_header(&mut self) -> Result<SourceSpan, ParseError> {
        let first = self.advance().clone();
        match &first.kind {
            TokenKind::Ident(word) if word == "SENSYS" => {}
            TokenKind::Ident(word) if word.eq_ignore_ascii_case("SENSYS") => {
                return Err(ParseError::new(
                    "keyword must be uppercase `SENSYS`",
                    first.span,
                ))
            }
            _ => return Err(ParseError::new("expected `SENSYS 1` header", first.span)),
        }
        let version = self.advance().clone();
        match &version.kind {
            TokenKind::Number(value) if value == "1" => Ok(first.span),
            TokenKind::Number(value) => Err(ParseError::new(
                format!("unsupported SenSys language version `{value}`"),
                version.span,
            )),
            _ => Err(ParseError::new(
                "expected SenSys language version",
                version.span,
            )),
        }
    }

    fn parse_program(&mut self) -> Result<ProgramAst, Vec<ParseError>> {
        let start = self.parse_header().map_err(|e| vec![e])?;
        let mut program = ProgramAst {
            tools: Vec::new(),
            env: None,
            agents: None,
            runtime: None,
            policies: Vec::new(),
            span: start,
        };
        let mut errors = Vec::new();
        while !self.eof() {
            let before = self.index;
            if let Err(e) = self.parse_item(&mut program) {
                errors.push(e);
                if errors.len() >= MAX_ERRORS {
                    break;
                }
                self.recover(before);
            }
        }
        program.span = join(start, self.previous_span());
        if errors.is_empty() {
            Ok(program)
        } else {
            Err(errors)
        }
    }

    fn parse_item(&mut self, program: &mut ProgramAst) -> Result<(), ParseError> {
        if self.at_word("TOOL") {
            program.tools.push(self.parse_tool()?);
        } else if self.at_word("ENV") {
            if program.env.is_some() {
                return Err(self.err("duplicate `ENV` declaration"));
            }
            program.env = Some(self.parse_env()?);
        } else if self.at_word("AGENTS") {
            if program.agents.is_some() {
                return Err(self.err("duplicate `AGENTS` declaration"));
            }
            program.agents = Some(self.parse_agents()?);
        } else if self.at_word("RUNTIME") {
            if program.runtime.is_some() {
                return Err(self.err("duplicate `RUNTIME` declaration"));
            }
            program.runtime = Some(self.parse_runtime()?);
        } else if self.at_word("POLICY") {
            program.policies.push(self.parse_policy()?);
        } else {
            return Err(self.unexpected("expected TOOL, ENV, AGENTS, RUNTIME, or POLICY", &TOP_LEVEL));
        }
        Ok(())
    }

    /// Whether the current token starts a top-level declaration on a new line.
    fn at_declaration(&self) -> bool {
        let t = self.current();
        let starts_line = self.index == 0 || self.tokens[self.index - 1].span.line < t.span.line;
        starts_line && matches!(&t.kind, TokenKind::Ident(w) if TOP_LEVEL.contains(&w.as_str()))
    }

    /// Skips to the next top-level declaration, always moving forward.
    fn recover(&mut self, before: usize) {
        if self.index == before {
            self.advance();
        }
        while !self.eof() && !self.at_declaration() {
            self.advance();
        }
    }

    fn parse_tool(&mut self) -> Result<ToolDeclAst, ParseError> {
        let start = self.expect_word("TOOL")?.span;
        let name = self.ident("tool name")?;
        self.expect(TokenKind::LBrace, "`{`")?;
        let mut args = None;
        let mut result = None;
        while !self.at(&TokenKind::RBrace) {
            if self.take_word("ARGS") {
                if args.is_some() {
                    return Err(self.err_prev("duplicate ARGS block"));
                }
                args = Some(self.parse_fields(false)?);
            } else if self.take_word("RESULT") {
                if result.is_some() {
                    return Err(self.err_prev("duplicate RESULT block"));
                }
                result = Some(self.parse_fields(false)?);
            } else {
                return Err(self.err("expected ARGS or RESULT"));
            }
        }
        let end = self.expect(TokenKind::RBrace, "`}`")?.span;
        Ok(ToolDeclAst {
            name,
            args: args.unwrap_or_default(),
            result: result.unwrap_or_default(),
            span: join(start, end),
        })
    }

    fn parse_env(&mut self) -> Result<EnvDeclAst, ParseError> {
        let start = self.expect_word("ENV")?.span;
        let fields = self.parse_fields(true)?;
        Ok(EnvDeclAst {
            fields,
            span: join(start, self.previous_span()),
        })
    }

    fn parse_agents(&mut self) -> Result<AgentsDeclAst, ParseError> {
        let start = self.expect_word("AGENTS")?.span;
        self.expect(TokenKind::LBrace, "`{`")?;
        let mut agent_ids = Vec::new();
        while !self.at(&TokenKind::RBrace) {
            agent_ids.push(self.ident("agent id")?);
            self.take(&TokenKind::Comma);
        }
        let end = self.expect(TokenKind::RBrace, "`}`")?.span;
        Ok(AgentsDeclAst {
            agent_ids,
            span: join(start, end),
        })
    }

    fn parse_runtime(&mut self) -> Result<RuntimeDeclAst, ParseError> {
        let start = self.expect_word("RUNTIME")?.span;
        self.expect(TokenKind::LBrace, "`{`")?;
        let mut unmatched = None;
        let mut malformed = None;
        let mut missing = None;
        let mut evaluation = None;
        let mut lateness = None;
        while !self.at(&TokenKind::RBrace) {
            let key = self.word("runtime key")?;
            self.expect(TokenKind::Colon, "`:`")?;
            if key == "MAX_LATENESS" {
                if lateness.is_some() {
                    return Err(self.err_prev("duplicate runtime key"));
                }
                lateness = Some(self.parse_duration_literal()?);
                self.take(&TokenKind::Comma);
                continue;
            }
            let effect = self.parse_effect()?;
            match key.as_str() {
                "UNMATCHED_TOOL" if unmatched.is_none() => unmatched = Some(effect),
                "MALFORMED_EVENT" if malformed.is_none() => malformed = Some(effect),
                "MISSING_VALUE" if missing.is_none() => missing = Some(effect),
                "EVALUATION_ERROR" if evaluation.is_none() => evaluation = Some(effect),
                "UNMATCHED_TOOL" | "MALFORMED_EVENT" | "MISSING_VALUE" | "EVALUATION_ERROR" => {
                    return Err(self.err_prev("duplicate runtime key"))
                }
                _ => return Err(self.err_prev("unknown runtime key")),
            }
            self.take(&TokenKind::Comma);
        }
        let end = self.expect(TokenKind::RBrace, "`}`")?.span;
        Ok(RuntimeDeclAst {
            unmatched_tool: unmatched.unwrap_or(EffectAst::Block),
            malformed_event: malformed.unwrap_or(EffectAst::Block),
            missing_value: missing.unwrap_or(EffectAst::Block),
            evaluation_error: evaluation.unwrap_or(EffectAst::Block),
            max_lateness: lateness,
            span: join(start, end),
        })
    }

    /// `<number><unit>` such as `30s`, as written in `WITHIN` windows.
    fn parse_duration_literal(&mut self) -> Result<String, ParseError> {
        let token = self.advance().clone();
        let TokenKind::Number(number) = token.kind else {
            return Err(ParseError::new("expected duration", token.span));
        };
        let unit = self.word("duration unit")?;
        if !is_duration_unit(&unit) {
            return Err(self.err_prev("unknown duration unit"));
        }
        Ok(format!("{number}{unit}"))
    }

    fn parse_policy(&mut self) -> Result<PolicyAst, ParseError> {
        let start = self.expect_word("POLICY")?.span;
        let id = self.ident("policy id")?;
        let open = self.expect(TokenKind::LBrace, "`{`")?.span;
        let mut description = None;
        if self.take_word("DESCRIPTION") {
            description = Some(self.string("description")?);
        }
        let trigger_start = self.expect_word("WHEN")?.span;
        let tool = self.ident("trigger tool")?;
        self.expect(TokenKind::Dot, "`.`")?;
        self.expect_word("PROPOSED")?;
        let mut trigger_filters = Vec::new();
        while self.take_word("WHERE") {
            trigger_filters.push(self.parse_expr()?);
        }
        let trigger = TriggerAst {
            tool,
            filters: trigger_filters,
            span: join(trigger_start, self.previous_span()),
        };
        let mut bindings = Vec::new();
        let mut requirements = Vec::new();
        let mut pass = None;
        let mut fail = None;
        let mut missing = None;
        let mut error = None;
        let mut effect_span = trigger.span;
        let (mut pass_span, mut fail_span) = (trigger.span, trigger.span);
        while !self.at(&TokenKind::RBrace) {
            if self.take_word("LET") {
                let bind_start = self.previous_span();
                let name = self.ident("binding name")?;
                self.expect(TokenKind::Eq, "`=`")?;
                let query = self.parse_query()?;
                let span = join(bind_start, query.span);
                bindings.push(BindingAst { name, query, span });
            } else if self.take_word("REQUIRE") {
                requirements.push(self.parse_expr()?);
            } else if self.take_word("ON") {
                let on_start = self.previous_span();
                let target = self.word("policy outcome")?;
                let effect = self.parse_effect()?;
                effect_span = join(on_start, self.previous_span());
                match target.as_str() {
                    "PASS" if pass.is_none() => {
                        pass = Some(effect);
                        pass_span = effect_span;
                    }
                    "FAIL" if fail.is_none() => {
                        fail = Some(effect);
                        fail_span = effect_span;
                    }
                    "MISSING" if missing.is_none() => missing = Some(effect),
                    "ERROR" if error.is_none() => error = Some(effect),
                    "PASS" | "FAIL" | "MISSING" | "ERROR" => {
                        return Err(self.err_prev("duplicate policy outcome effect"))
                    }
                    other => {
                        return Err(self
                            .err_prev("expected PASS, FAIL, MISSING, or ERROR")
                            .maybe_help(did_you_mean(other, &OUTCOMES)))
                    }
                }
            } else if self.eof() || self.at_declaration() {
                return Err(self
                    .unexpected(format!("unclosed `{{` of POLICY `{id}`"), &[])
                    .note("the policy's `{` opened here", open));
            } else {
                return Err(self.unexpected("expected LET, REQUIRE, ON, or `}`", &POLICY_BODY));
            }
        }
        let end = self.expect(TokenKind::RBrace, "`}`")?.span;
        Ok(PolicyAst {
            id,
            description,
            trigger,
            bindings,
            requirements,
            effects: EffectsAst {
                on_pass: pass.ok_or_else(|| ParseError::new("missing `ON PASS`", end))?,
                on_fail: fail.ok_or_else(|| ParseError::new("missing `ON FAIL`", end))?,
                on_missing: missing,
                on_error: error,
                on_pass_span: pass_span,
                on_fail_span: fail_span,
                span: effect_span,
            },
            span: join(start, end),
        })
    }

    fn parse_query(&mut self) -> Result<QueryAst, ParseError> {
        let start = self.expect_word("SELECT")?.span;
        let mode = if self.take_word("LATEST") {
            SelectModeAst::Latest
        } else if self.take_word("FIRST") {
            SelectModeAst::First
        } else if self.take_word("ALL") {
            SelectModeAst::All
        } else if self.take_word("DISTINCT") {
            SelectModeAst::Distinct
        } else {
            SelectModeAst::Scalar
        };
        let value = self.parse_expr()?;
        let select = SelectAst {
            mode,
            span: join(start, value.span),
            value,
        };
        self.expect_word("FROM")?;
        let from = self.parse_relation()?;
        let mut joins = Vec::new();
        while self.take_word("JOIN") {
            let join_start = self.previous_span();
            let relation = self.parse_relation()?;
            self.expect_word("ON")?;
            let on = self.parse_expr()?;
            joins.push(JoinAst {
                span: join(join_start, on.span),
                relation,
                on,
            });
        }
        let mut filters = Vec::new();
        while self.take_word("WHERE") {
            filters.push(self.parse_expr()?);
        }
        let temporal = if self.take_word("BEFORE") {
            let s = self.previous_span();
            let anchor = self.parse_expr()?;
            Some(TemporalScopeAst::Before {
                span: join(s, anchor.span),
                anchor,
            })
        } else if self.take_word("WITHIN") {
            Some(self.parse_within()?)
        } else {
            None
        };
        let mut group_by = Vec::new();
        if self.take_word("GROUP") {
            self.expect_word("BY")?;
            group_by.push(self.parse_expr()?);
            while self.take(&TokenKind::Comma) {
                group_by.push(self.parse_expr()?);
            }
        }
        let having = if self.take_word("HAVING") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        let mut order_by = Vec::new();
        if self.take_word("ORDER") {
            self.expect_word("BY")?;
            loop {
                let expr = self.parse_expr()?;
                let direction = if self.take_word("DESC") {
                    OrderDirectionAst::Desc
                } else {
                    self.take_word("ASC");
                    OrderDirectionAst::Asc
                };
                let span = join(expr.span, self.previous_span());
                order_by.push(OrderKeyAst {
                    expr,
                    direction,
                    span,
                });
                if !self.take(&TokenKind::Comma) {
                    break;
                }
            }
        }
        Ok(QueryAst {
            select,
            from,
            joins,
            filters,
            temporal,
            group_by,
            having,
            order_by,
            span: join(start, self.previous_span()),
        })
    }

    fn parse_relation(&mut self) -> Result<RelationAst, ParseError> {
        let start = self.current().span;
        let name = self.ident("relation source")?;
        let source = if self.take(&TokenKind::Dot) {
            let status_word = self.word("event status")?;
            let status = match status_word.as_str() {
                "COMPLETED" => HistoricalStatusAst::Completed,
                "FAILED" => HistoricalStatusAst::Failed,
                "PROPOSED" => HistoricalStatusAst::Proposed,
                other => {
                    return Err(self
                        .err_prev("expected COMPLETED or FAILED")
                        .maybe_help(did_you_mean(other, &["COMPLETED", "FAILED"])))
                }
            };
            RelationSourceAst::ToolStream { tool: name, status }
        } else {
            RelationSourceAst::Binding { name }
        };
        self.expect_word("AS")?;
        let alias = self.ident("relation alias")?;
        let temporal = if self.take_word("BEFORE") {
            let scope_start = self.previous_span();
            let anchor = self.parse_expr()?;
            Some(TemporalScopeAst::Before {
                span: join(scope_start, anchor.span),
                anchor,
            })
        } else if self.take_word("WITHIN") {
            Some(self.parse_within()?)
        } else {
            None
        };
        Ok(RelationAst {
            source,
            alias,
            temporal,
            span: join(start, self.previous_span()),
        })
    }

    fn parse_within(&mut self) -> Result<TemporalScopeAst, ParseError> {
        let start = self.previous_span();
        let token = self.advance().clone();
        let TokenKind::Number(number) = token.kind else {
            return Err(ParseError::new("expected WITHIN window", token.span));
        };
        if self.take_word("STEPS") {
            let steps = number.parse::<u64>().map_err(|_| {
                ParseError::new("step window must be a non-negative integer", token.span)
            })?;
            return Ok(TemporalScopeAst::WithinSteps {
                steps,
                span: join(start, self.previous_span()),
            });
        }
        let unit = self.word("duration unit")?;
        if !is_duration_unit(&unit) {
            return Err(self.err_prev("unknown duration unit"));
        }
        Ok(TemporalScopeAst::WithinDuration {
            literal: format!("{number}{unit}"),
            span: join(start, self.previous_span()),
        })
    }

    fn parse_fields(&mut self, defaults: bool) -> Result<Vec<FieldDeclAst>, ParseError> {
        self.expect(TokenKind::LBrace, "`{`")?;
        let mut fields = Vec::new();
        while !self.at(&TokenKind::RBrace) {
            let start = self.current().span;
            let name = self.ident("field name")?;
            self.expect(TokenKind::Colon, "`:`")?;
            let ty = self.parse_type()?;
            let optional = self.take(&TokenKind::Question);
            let default = if self.take(&TokenKind::Eq) {
                if !defaults {
                    return Err(self.err_prev("defaults are allowed only in ENV"));
                }
                Some(self.parse_expr()?)
            } else {
                None
            };
            let end = default
                .as_ref()
                .map(|e| e.span)
                .unwrap_or_else(|| self.previous_span());
            fields.push(FieldDeclAst {
                name,
                ty,
                optional,
                default,
                span: join(start, end),
            });
            self.take(&TokenKind::Comma);
        }
        self.expect(TokenKind::RBrace, "`}`")?;
        Ok(fields)
    }

    fn parse_type(&mut self) -> Result<TypeAst, ParseError> {
        let token = self.advance().clone();
        let word = match token.kind {
            TokenKind::Ident(word) => word,
            TokenKind::Null => return Ok(TypeAst::Null(token.span)),
            _ => return Err(ParseError::new("expected type", token.span)),
        };
        match word.as_str() {
            "string" => Ok(TypeAst::String(token.span)),
            "number" => Ok(TypeAst::Number(token.span)),
            "boolean" => Ok(TypeAst::Boolean(token.span)),
            "timestamp" => Ok(TypeAst::Timestamp(token.span)),
            "duration" => Ok(TypeAst::Duration(token.span)),
            "null" => Ok(TypeAst::Null(token.span)),
            "any" => Ok(TypeAst::Any(token.span)),
            "array" => {
                self.expect(TokenKind::Less, "`<`")?;
                let inner = self.parse_type()?;
                let end = self.expect(TokenKind::Greater, "`>`")?.span;
                Ok(TypeAst::Array(Box::new(inner), join(token.span, end)))
            }
            "object" => {
                let fields = self.parse_fields(false)?;
                Ok(TypeAst::Object(
                    fields,
                    join(token.span, self.previous_span()),
                ))
            }
            other => Err(ParseError::new(format!("unknown type `{other}`"), token.span)
                .maybe_help(crate::diagnostic::suggestion(other, TYPES))),
        }
    }

    fn parse_expr(&mut self) -> Result<ExprAst, ParseError> {
        self.parse_or()
    }
    fn parse_or(&mut self) -> Result<ExprAst, ParseError> {
        let mut left = self.parse_and()?;
        while self.take_word("OR") {
            let right = self.parse_and()?;
            left = self.binary(BinaryOpAst::Or, left, right);
        }
        Ok(left)
    }
    fn parse_and(&mut self) -> Result<ExprAst, ParseError> {
        let mut left = self.parse_compare()?;
        while self.take_word("AND") {
            let right = self.parse_compare()?;
            left = self.binary(BinaryOpAst::And, left, right);
        }
        Ok(left)
    }
    fn parse_compare(&mut self) -> Result<ExprAst, ParseError> {
        let left = self.parse_add()?;
        let unary = if self.take_word("EXISTS") {
            Some(UnaryOpAst::Exists)
        } else if self.at_word("NOT") && self.at_word_n(1, "EXISTS") {
            self.advance();
            self.advance();
            Some(UnaryOpAst::NotExists)
        } else {
            None
        };
        if let Some(op) = unary {
            let span = join(left.span, self.previous_span());
            return Ok(self.expr(
                ExprKindAst::Unary {
                    op,
                    expr: Box::new(left),
                },
                span,
            ));
        }
        let op = if self.take(&TokenKind::EqEq) {
            Some(BinaryOpAst::Eq)
        } else if self.take(&TokenKind::NotEq) {
            Some(BinaryOpAst::Neq)
        } else if self.take(&TokenKind::GreaterEq) {
            Some(BinaryOpAst::Gte)
        } else if self.take(&TokenKind::Greater) {
            Some(BinaryOpAst::Gt)
        } else if self.take(&TokenKind::LessEq) {
            Some(BinaryOpAst::Lte)
        } else if self.take(&TokenKind::Less) {
            Some(BinaryOpAst::Lt)
        } else if self.take_word("IN") {
            Some(BinaryOpAst::In)
        } else if self.at_word("NOT") && self.at_word_n(1, "IN") {
            self.advance();
            self.advance();
            Some(BinaryOpAst::NotIn)
        } else {
            None
        };
        if let Some(op) = op {
            let right = self.parse_add()?;
            Ok(self.binary(op, left, right))
        } else {
            Ok(left)
        }
    }
    fn parse_add(&mut self) -> Result<ExprAst, ParseError> {
        let mut left = self.parse_mul()?;
        loop {
            let op = if self.take(&TokenKind::Plus) {
                Some(BinaryOpAst::Add)
            } else if self.take(&TokenKind::Minus) {
                Some(BinaryOpAst::Subtract)
            } else {
                None
            };
            let Some(op) = op else { break };
            let right = self.parse_mul()?;
            left = self.binary(op, left, right);
        }
        Ok(left)
    }
    fn parse_mul(&mut self) -> Result<ExprAst, ParseError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = if self.take(&TokenKind::Star) {
                Some(BinaryOpAst::Multiply)
            } else if self.take(&TokenKind::Slash) {
                Some(BinaryOpAst::Divide)
            } else {
                None
            };
            let Some(op) = op else { break };
            let right = self.parse_unary()?;
            left = self.binary(op, left, right);
        }
        Ok(left)
    }
    fn parse_unary(&mut self) -> Result<ExprAst, ParseError> {
        let start = self.current().span;
        let op = if self.take_word("NOT") {
            Some(UnaryOpAst::Not)
        } else if self.take(&TokenKind::Minus) {
            Some(UnaryOpAst::Negate)
        } else if self.take(&TokenKind::Plus) {
            Some(UnaryOpAst::Positive)
        } else {
            None
        };
        if let Some(op) = op {
            let value = self.parse_unary()?;
            let span = join(start, value.span);
            Ok(self.expr(
                ExprKindAst::Unary {
                    op,
                    expr: Box::new(value),
                },
                span,
            ))
        } else {
            self.parse_primary()
        }
    }

    fn parse_primary(&mut self) -> Result<ExprAst, ParseError> {
        let token = self.advance().clone();
        match token.kind {
            TokenKind::String(v) => {
                Ok(self.expr(ExprKindAst::Literal(LiteralAst::String(v)), token.span))
            }
            TokenKind::Number(v) => {
                let adjacent_unit = match &self.current().kind {
                    TokenKind::Ident(unit)
                        if token.span.end == self.current().span.start
                            && is_duration_unit(unit) =>
                    {
                        Some(unit.clone())
                    }
                    _ => None,
                };
                let kind = if self.take(&TokenKind::Percent) {
                    ExprKindAst::Literal(LiteralAst::Percentage(v))
                } else if let Some(unit) = adjacent_unit {
                    self.advance();
                    ExprKindAst::Literal(LiteralAst::Duration(format!("{v}{unit}")))
                } else {
                    ExprKindAst::Literal(LiteralAst::Number(v))
                };
                Ok(self.expr(kind, join(token.span, self.previous_span())))
            }
            TokenKind::True | TokenKind::False | TokenKind::Null => Err(ParseError::new(
                "literals must be uppercase: TRUE, FALSE, or NULL",
                token.span,
            )),
            TokenKind::LParen => {
                let value = self.parse_expr()?;
                let end = self.expect(TokenKind::RParen, "`)`")?.span;
                Ok(ExprAst {
                    span: join(token.span, end),
                    ..value
                })
            }
            TokenKind::LBracket => self.parse_array(token.span),
            TokenKind::LBrace => self.parse_record(token.span),
            TokenKind::Ident(word) => {
                if word == "TRUE" {
                    return Ok(
                        self.expr(ExprKindAst::Literal(LiteralAst::Boolean(true)), token.span)
                    );
                }
                if word == "FALSE" {
                    return Ok(
                        self.expr(ExprKindAst::Literal(LiteralAst::Boolean(false)), token.span)
                    );
                }
                if word == "NULL" {
                    return Ok(self.expr(ExprKindAst::Literal(LiteralAst::Null), token.span));
                }
                if self.at(&TokenKind::LParen) {
                    if let Some(aggregate) = aggregate_word(&word) {
                        return self.parse_aggregate(token.span, aggregate);
                    }
                    if let Some(quantifier) = quantifier_word(&word) {
                        return self.parse_collection_quantifier(token.span, quantifier);
                    }
                    return Err(ParseError::new(
                        format!("unknown function `{word}`"),
                        token.span,
                    ));
                }
                let mut segments = vec![word];
                while self.take(&TokenKind::Dot) {
                    segments.push(self.ident("path segment")?);
                }
                Ok(self.expr(
                    ExprKindAst::Path(segments),
                    join(token.span, self.previous_span()),
                ))
            }
            _ => Err(ParseError::new("expected expression", token.span)),
        }
    }

    fn parse_array(&mut self, start: SourceSpan) -> Result<ExprAst, ParseError> {
        let mut items = Vec::new();
        while !self.at(&TokenKind::RBracket) {
            items.push(self.parse_expr()?);
            if !self.take(&TokenKind::Comma) && !self.at(&TokenKind::RBracket) {
                return Err(self.err("expected `,` or `]`"));
            }
        }
        let end = self.expect(TokenKind::RBracket, "`]`")?.span;
        Ok(self.expr(ExprKindAst::Array(items), join(start, end)))
    }

    fn parse_record(&mut self, start: SourceSpan) -> Result<ExprAst, ParseError> {
        let mut fields = Vec::new();
        while !self.at(&TokenKind::RBrace) {
            let name = self.ident("record field")?;
            self.expect(TokenKind::Colon, "`:`")?;
            fields.push((name, self.parse_expr()?));
            self.take(&TokenKind::Comma);
        }
        let end = self.expect(TokenKind::RBrace, "`}`")?.span;
        Ok(self.expr(ExprKindAst::Record(fields), join(start, end)))
    }

    fn parse_aggregate(
        &mut self,
        start: SourceSpan,
        function: AggregateAst,
    ) -> Result<ExprAst, ParseError> {
        self.expect(TokenKind::LParen, "`(`")?;
        let argument = if self.at(&TokenKind::RParen) {
            None
        } else {
            Some(Box::new(self.parse_expr()?))
        };
        let end = self.expect(TokenKind::RParen, "`)`")?.span;
        Ok(self.expr(
            ExprKindAst::Aggregate { function, argument },
            join(start, end),
        ))
    }

    fn parse_collection_quantifier(
        &mut self,
        start: SourceSpan,
        quantifier: CollectionQuantifierAst,
    ) -> Result<ExprAst, ParseError> {
        self.expect(TokenKind::LParen, "`(`")?;
        let variable = self.ident("quantifier variable")?;
        self.expect_word("IN")?;
        let collection = self.parse_expr()?;
        self.expect(TokenKind::Comma, "`,`")?;
        let predicate = self.parse_expr()?;
        let end = self.expect(TokenKind::RParen, "`)`")?.span;
        Ok(self.expr(
            ExprKindAst::CollectionQuantifier {
                quantifier,
                variable,
                collection: Box::new(collection),
                predicate: Box::new(predicate),
            },
            join(start, end),
        ))
    }

    fn parse_effect(&mut self) -> Result<EffectAst, ParseError> {
        let token = self.advance().clone();
        let TokenKind::Ident(word) = token.kind else {
            return Err(ParseError::new("expected decision", token.span));
        };
        match word.as_str() {
            "ALLOW" => Ok(EffectAst::Allow),
            "WARN" => Ok(EffectAst::Warn),
            "REQUIRE_HUMAN_APPROVAL" => Ok(EffectAst::RequireHumanApproval),
            "BLOCK" => Ok(EffectAst::Block),
            other => Err(ParseError::new(
                "expected ALLOW, WARN, REQUIRE_HUMAN_APPROVAL, or BLOCK",
                token.span,
            )
            .maybe_help(did_you_mean(other, &DECISIONS))),
        }
    }

    fn binary(&mut self, op: BinaryOpAst, left: ExprAst, right: ExprAst) -> ExprAst {
        let span = join(left.span, right.span);
        self.expr(
            ExprKindAst::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            },
            span,
        )
    }
    fn expr(&mut self, kind: ExprKindAst, span: SourceSpan) -> ExprAst {
        let id = NodeId(self.next_node);
        self.next_node += 1;
        ExprAst { id, kind, span }
    }
    fn at_word(&self, expected: &str) -> bool {
        self.at_word_n(0, expected)
    }
    fn at_word_n(&self, n: usize, expected: &str) -> bool {
        matches!(self.tokens.get(self.index+n).map(|t| &t.kind), Some(TokenKind::Ident(v)) if v == expected)
    }
    fn take_word(&mut self, expected: &str) -> bool {
        if self.at_word(expected) {
            self.advance();
            true
        } else {
            false
        }
    }
    fn expect_word(&mut self, expected: &str) -> Result<Token, ParseError> {
        let t = self.advance().clone();
        match &t.kind {
            TokenKind::Ident(v) if v == expected => Ok(t),
            TokenKind::Ident(v) if v.eq_ignore_ascii_case(expected) => Err(ParseError::new(
                format!("expected `{expected}`; keywords are uppercase"),
                t.span,
            )
            .help(format!("write `{expected}`"))),
            TokenKind::Ident(v) => Err(ParseError::new(format!("expected `{expected}`, found `{v}`"), t.span)
                .maybe_help(did_you_mean(v, &[expected]))),
            _ => Err(self.unexpected_at(&t, format!("expected `{expected}`"), &[])),
        }
    }

    /// An error at the current token, with a hint when it looks like a typo
    /// of one of `candidates`, a single `=`, or the end of the file.
    fn unexpected(&self, msg: impl Into<String>, candidates: &[&str]) -> ParseError {
        self.unexpected_at(self.current(), msg, candidates)
    }

    fn unexpected_at(&self, t: &Token, msg: impl Into<String>, candidates: &[&str]) -> ParseError {
        let msg = msg.into();
        match &t.kind {
            TokenKind::Ident(v) => {
                ParseError::new(format!("{msg}, found `{v}`"), t.span).maybe_help(did_you_mean(v, candidates))
            }
            TokenKind::Eq => ParseError::new(format!("{msg}, found `=`"), t.span)
                .help("use `==` to compare values"),
            TokenKind::Eof => ParseError::new(format!("{msg}, found end of file"), t.span),
            _ => ParseError::new(msg, t.span),
        }
    }
    fn word(&mut self, label: &str) -> Result<String, ParseError> {
        let t = self.advance().clone();
        if let TokenKind::Ident(v) = t.kind {
            Ok(v)
        } else {
            Err(ParseError::new(format!("expected {label}"), t.span))
        }
    }
    fn ident(&mut self, label: &str) -> Result<String, ParseError> {
        let span = self.current().span;
        let value = self.word(label)?;
        if is_reserved_identifier(&value) {
            Err(ParseError::new(
                format!("reserved word `{value}` cannot be used as {label}"),
                span,
            ))
        } else {
            Ok(value)
        }
    }
    fn string(&mut self, label: &str) -> Result<String, ParseError> {
        let t = self.advance().clone();
        if let TokenKind::String(v) = t.kind {
            Ok(v)
        } else {
            Err(ParseError::new(format!("expected {label}"), t.span))
        }
    }
    fn at(&self, kind: &TokenKind) -> bool {
        self.current().kind == *kind
    }
    fn take(&mut self, kind: &TokenKind) -> bool {
        if self.at(kind) {
            self.advance();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, kind: TokenKind, label: &str) -> Result<Token, ParseError> {
        let t = self.advance().clone();
        if t.kind == kind {
            Ok(t)
        } else {
            Err(self.unexpected_at(&t, format!("expected {label}"), &[]))
        }
    }
    fn eof(&self) -> bool {
        matches!(self.current().kind, TokenKind::Eof)
    }
    fn current(&self) -> &Token {
        self.tokens
            .get(self.index)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }
    fn advance(&mut self) -> &Token {
        let i = self.index;
        if !self.eof() {
            self.index += 1
        };
        &self.tokens[i]
    }
    fn previous_span(&self) -> SourceSpan {
        if self.index == 0 {
            self.current().span
        } else {
            self.tokens[self.index - 1].span
        }
    }
    fn err(&self, msg: impl Into<String>) -> ParseError {
        ParseError::new(msg, self.current().span)
    }
    fn err_prev(&self, msg: impl Into<String>) -> ParseError {
        ParseError::new(msg, self.previous_span())
    }
}

/// `did you mean `x`?` for a misspelled keyword or name.
fn did_you_mean(word: &str, candidates: &[&str]) -> Option<String> {
    crate::diagnostic::closest(word, candidates.iter().copied()).map(|c| format!("did you mean `{c}`?"))
}

const TOP_LEVEL: [&str; 5] = ["TOOL", "ENV", "AGENTS", "RUNTIME", "POLICY"];
const POLICY_BODY: [&str; 4] = ["LET", "REQUIRE", "ON", "WHERE"];
const OUTCOMES: [&str; 4] = ["PASS", "FAIL", "MISSING", "ERROR"];
const DECISIONS: [&str; 4] = ["ALLOW", "WARN", "REQUIRE_HUMAN_APPROVAL", "BLOCK"];
const TYPES: [&str; 9] = ["string", "number", "boolean", "timestamp", "duration", "null", "any", "array", "object"];

fn aggregate_word(word: &str) -> Option<AggregateAst> {
    match word {
        "COUNT" => Some(AggregateAst::Count),
        "SUM" => Some(AggregateAst::Sum),
        "MIN" => Some(AggregateAst::Min),
        "MAX" => Some(AggregateAst::Max),
        _ => None,
    }
}
fn quantifier_word(word: &str) -> Option<CollectionQuantifierAst> {
    match word {
        "ALL" => Some(CollectionQuantifierAst::All),
        "ANY" => Some(CollectionQuantifierAst::Any),
        "NONE" => Some(CollectionQuantifierAst::None),
        _ => None,
    }
}
fn is_duration_unit(word: &str) -> bool {
    matches!(word, "ns" | "us" | "ms" | "s" | "m" | "h" | "d")
}
fn is_reserved_identifier(word: &str) -> bool {
    matches!(
        word,
        "SENSYS"
            | "TOOL"
            | "ARGS"
            | "RESULT"
            | "ENV"
            | "AGENTS"
            | "RUNTIME"
            | "POLICY"
            | "DESCRIPTION"
            | "WHEN"
            | "LET"
            | "REQUIRE"
            | "ON"
            | "PASS"
            | "FAIL"
            | "MISSING"
            | "ERROR"
            | "SELECT"
            | "LATEST"
            | "FIRST"
            | "ALL"
            | "DISTINCT"
            | "FROM"
            | "AS"
            | "JOIN"
            | "WHERE"
            | "BEFORE"
            | "WITHIN"
            | "STEPS"
            | "GROUP"
            | "BY"
            | "HAVING"
            | "ORDER"
            | "ASC"
            | "DESC"
            | "AND"
            | "OR"
            | "NOT"
            | "IN"
            | "EXISTS"
            | "COUNT"
            | "SUM"
            | "MIN"
            | "MAX"
            | "ANY"
            | "NONE"
            | "PROPOSED"
            | "COMPLETED"
            | "FAILED"
            | "ALLOW"
            | "WARN"
            | "REQUIRE_HUMAN_APPROVAL"
            | "BLOCK"
            | "TRUE"
            | "FALSE"
            | "NULL"
            | "UNMATCHED_TOOL"
            | "MALFORMED_EVENT"
            | "MISSING_VALUE"
            | "EVALUATION_ERROR"
            | "event"
            | "env"
    )
}
fn join(a: SourceSpan, b: SourceSpan) -> SourceSpan {
    SourceSpan::new(a.start, b.end, a.line, a.column)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_expression_precedence_and_trigger_filter() {
        let source = r#"SENSYS 1
        TOOL pay { ARGS { amount: number } RESULT {} }
        POLICY p {
          WHEN pay.PROPOSED WHERE event.args.amount > 10
          REQUIRE event.args.amount + 2 * 3 <= 100
          ON PASS ALLOW ON FAIL BLOCK
        }"#;
        let ast = parse_sensys(source).unwrap();
        assert_eq!(ast.policies[0].trigger.filters.len(), 1);
        assert_eq!(ast.policies[0].requirements.len(), 1);
    }
}
