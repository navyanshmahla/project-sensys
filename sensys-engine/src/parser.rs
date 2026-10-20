use crate::ast::{
    AgentsDeclAst, CountCompareAst, CountCompareAstOp, DescriptionAst, EffectsAst, EnvDeclAst,
    FieldDeclAst, SenSysFileAst, MatchAst, OperandAst, PolicyAst, PredicateAst, RequirementAst,
    RuntimeDecisionAst, RuntimeDeclAst, ScopeAst, SourceSpan, ToolDeclAst, TypeAst, WhenAst,
};
use crate::diagnostic::{CompileError, ParseError};
use crate::ir::CompiledSenSysBundleIr;
use crate::lexer::{lex_sensys, Token, TokenKind};
use crate::lower::{lower_sensys_file_ast, LoweringContext};
use crate::semantic::validate_sensys_file_ast;
use crate::syntax::{SourceEffect, SourcePredicateOp, SourceQuantifier, SourceStatus};
use serde_json::{json, Number, Value};

pub fn parse_sensys(source: &str) -> Result<SenSysFileAst, ParseError> {
    let tokens = lex_sensys(source).map_err(|err| ParseError::new(err.message, err.span))?;
    Parser::new(tokens).parse_file()
}

pub fn compile_sensys_source(
    source: &str,
    ctx: LoweringContext,
) -> Result<CompiledSenSysBundleIr, CompileError> {
    let ast = parse_sensys(source)?;
    validate_sensys_file_ast(&ast)?;
    Ok(lower_sensys_file_ast(ast, ctx)?)
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, index: 0 }
    }

    fn parse_file(&mut self) -> Result<SenSysFileAst, ParseError> {
        let start = self.current().span;
        let mut tools = Vec::new();
        let mut env = None;
        let mut agents = None;
        let mut runtime = None;
        let mut policies = Vec::new();

        while !self.at_eof() {
            if self.check_ident("tool") {
                tools.push(self.parse_tool_decl()?);
            } else if self.check_ident("env") {
                if env.is_some() {
                    return Err(self.error_current("duplicate `env` declaration"));
                }
                env = Some(self.parse_env_decl()?);
            } else if self.check_ident("agents") {
                if agents.is_some() {
                    return Err(self.error_current("duplicate `agents` declaration"));
                }
                agents = Some(self.parse_agents_decl()?);
            } else if self.check_ident("runtime") {
                if runtime.is_some() {
                    return Err(self.error_current("duplicate `runtime` declaration"));
                }
                runtime = Some(self.parse_runtime_decl()?);
            } else if self.check_ident("policy") {
                policies.push(self.parse_policy()?);
            } else {
                return Err(self.error_current("expected top-level declaration"));
            }
        }

        let end = self.previous_span();
        Ok(SenSysFileAst {
            tools,
            env,
            agents,
            runtime,
            policies,
            span: join_spans(start, end),
        })
    }

    fn parse_tool_decl(&mut self) -> Result<ToolDeclAst, ParseError> {
        let start = self.expect_ident_word("tool")?.span;
        let name = self.expect_ident_value("tool name")?;
        self.expect_kind(TokenKind::LBrace, "`{`")?;

        let mut args = None;
        let mut result = None;

        while !self.check_kind(&TokenKind::RBrace) {
            if self.check_ident("args") {
                self.advance();
                args = Some(self.parse_field_block()?);
            } else if self.check_ident("result") {
                self.advance();
                result = Some(self.parse_field_block()?);
            } else {
                return Err(self.error_current("expected `args` or `result` block"));
            }
        }

        let end = self.expect_kind(TokenKind::RBrace, "`}`")?.span;
        Ok(ToolDeclAst {
            name,
            args: args.unwrap_or_default(),
            result: result.unwrap_or_default(),
            span: join_spans(start, end),
        })
    }

    fn parse_env_decl(&mut self) -> Result<EnvDeclAst, ParseError> {
        let start = self.expect_ident_word("env")?.span;
        let fields = self.parse_field_block()?;
        let end = self.previous_span();
        Ok(EnvDeclAst {
            fields,
            span: join_spans(start, end),
        })
    }

    fn parse_agents_decl(&mut self) -> Result<AgentsDeclAst, ParseError> {
        let start = self.expect_ident_word("agents")?.span;
        self.expect_kind(TokenKind::LBrace, "`{`")?;
        let mut agent_ids = Vec::new();
        while !self.check_kind(&TokenKind::RBrace) {
            agent_ids.push(self.expect_ident_value("agent id")?);
        }
        let end = self.expect_kind(TokenKind::RBrace, "`}`")?.span;
        Ok(AgentsDeclAst {
            agent_ids,
            span: join_spans(start, end),
        })
    }

    fn parse_runtime_decl(&mut self) -> Result<RuntimeDeclAst, ParseError> {
        let start = self.expect_ident_word("runtime")?.span;
        self.expect_kind(TokenKind::LBrace, "`{`")?;
        let mut unmatched_tool = None;
        let mut malformed_event = None;

        while !self.check_kind(&TokenKind::RBrace) {
            let key = self.expect_ident_value("runtime key")?;
            self.expect_kind(TokenKind::Colon, "`:`")?;
            let decision = self.parse_runtime_decision()?;
            match key.as_str() {
                "unmatched_tool" => unmatched_tool = Some(decision),
                "malformed_event" => malformed_event = Some(decision),
                _ => return Err(self.error_previous("unknown runtime key")),
            }
        }

        let end = self.expect_kind(TokenKind::RBrace, "`}`")?.span;
        Ok(RuntimeDeclAst {
            unmatched_tool: unmatched_tool
                .ok_or_else(|| ParseError::new("missing `unmatched_tool` runtime default", end))?,
            malformed_event: malformed_event
                .ok_or_else(|| ParseError::new("missing `malformed_event` runtime default", end))?,
            span: join_spans(start, end),
        })
    }

    fn parse_policy(&mut self) -> Result<PolicyAst, ParseError> {
        let start = self.expect_ident_word("policy")?.span;
        let id = self.expect_ident_value("policy id")?;
        self.expect_kind(TokenKind::LBrace, "`{`")?;

        let mut description = None;
        let mut when = None;
        let mut requirements = Vec::new();
        let mut on_pass = None;
        let mut on_fail = None;
        let mut effect_span = start;

        while !self.check_kind(&TokenKind::RBrace) {
            if self.check_ident("description") {
                description = Some(self.parse_description()?);
            } else if self.check_ident("when") {
                when = Some(self.parse_when()?);
            } else if self.check_ident("require") {
                requirements.push(self.parse_requirement()?);
            } else if self.check_ident("on") {
                let (target, effect, span) = self.parse_on_effect()?;
                effect_span = join_spans(effect_span, span);
                match target.as_str() {
                    "pass" => on_pass = Some(effect),
                    "fail" => on_fail = Some(effect),
                    _ => return Err(ParseError::new("expected `pass` or `fail`", span)),
                }
            } else {
                return Err(self.error_current("expected policy clause"));
            }
        }

        let end = self.expect_kind(TokenKind::RBrace, "`}`")?.span;
        Ok(PolicyAst {
            id,
            description,
            when: when.ok_or_else(|| ParseError::new("missing `when` clause", end))?,
            requirements,
            effects: EffectsAst {
                on_pass: on_pass.ok_or_else(|| ParseError::new("missing `on pass` clause", end))?,
                on_fail: on_fail.ok_or_else(|| ParseError::new("missing `on fail` clause", end))?,
                span: effect_span,
            },
            span: join_spans(start, end),
        })
    }

    fn parse_description(&mut self) -> Result<DescriptionAst, ParseError> {
        let start = self.expect_ident_word("description")?.span;
        let token = self.advance().clone();
        let TokenKind::String(value) = token.kind else {
            return Err(ParseError::new("expected description string", token.span));
        };
        Ok(DescriptionAst {
            value,
            span: join_spans(start, token.span),
        })
    }

    fn parse_when(&mut self) -> Result<WhenAst, ParseError> {
        let start = self.expect_ident_word("when")?.span;
        let tool = self.expect_ident_value("trigger tool")?;
        let status = self.parse_status()?;
        let end = self.previous_span();
        Ok(WhenAst {
            tool,
            status,
            where_clauses: Vec::new(),
            span: join_spans(start, end),
        })
    }

    fn parse_requirement(&mut self) -> Result<RequirementAst, ParseError> {
        let start = self.expect_ident_word("require")?.span;
        let quantifier = self.parse_quantifier()?;
        let scope = self.parse_scope()?;
        let count_compare = if quantifier == SourceQuantifier::Count {
            Some(self.parse_count_compare()?)
        } else {
            None
        };

        self.expect_kind(TokenKind::LBrace, "`{`")?;
        let mut agents = None;
        let mut match_ = None;
        let mut where_clauses = Vec::new();

        while !self.check_kind(&TokenKind::RBrace) {
            if self.check_ident("agents") {
                self.advance();
                agents = Some(self.parse_agent_filter()?);
            } else if self.check_ident("match") {
                match_ = Some(self.parse_match()?);
            } else if self.check_ident("where") {
                where_clauses.push(self.parse_where()?);
            } else {
                return Err(self.error_current("expected requirement clause"));
            }
        }

        let end = self.expect_kind(TokenKind::RBrace, "`}`")?.span;
        Ok(RequirementAst {
            id: None,
            quantifier,
            scope,
            agents,
            match_: match_.ok_or_else(|| ParseError::new("missing `match` clause", end))?,
            where_clauses,
            count_compare,
            span: join_spans(start, end),
        })
    }

    fn parse_match(&mut self) -> Result<MatchAst, ParseError> {
        let start = self.expect_ident_word("match")?.span;
        let tool = self.expect_ident_value("match tool")?;
        let status = self.parse_status()?;
        Ok(MatchAst {
            tool,
            status,
            span: join_spans(start, self.previous_span()),
        })
    }

    fn parse_where(&mut self) -> Result<PredicateAst, ParseError> {
        let start = self.expect_ident_word("where")?.span;
        let left = self.parse_operand()?;
        let op = self.parse_predicate_op()?;
        let right = if matches!(op, SourcePredicateOp::Exists | SourcePredicateOp::NotExists) {
            None
        } else {
            Some(self.parse_operand()?)
        };
        Ok(PredicateAst {
            left,
            op,
            right,
            span: join_spans(start, self.previous_span()),
        })
    }

    fn parse_field_block(&mut self) -> Result<Vec<FieldDeclAst>, ParseError> {
        self.expect_kind(TokenKind::LBrace, "`{`")?;
        let mut fields = Vec::new();
        while !self.check_kind(&TokenKind::RBrace) {
            fields.push(self.parse_field_decl()?);
        }
        self.expect_kind(TokenKind::RBrace, "`}`")?;
        Ok(fields)
    }

    fn parse_field_decl(&mut self) -> Result<FieldDeclAst, ParseError> {
        let name_token = self.advance().clone();
        let TokenKind::Ident(name) = name_token.kind else {
            return Err(ParseError::new("expected field name", name_token.span));
        };
        self.expect_kind(TokenKind::Colon, "`:`")?;
        let ty = self.parse_type()?;
        let optional = self.match_kind(&TokenKind::Question);
        let end = if optional {
            self.previous_span()
        } else {
            ty.span()
        };
        Ok(FieldDeclAst {
            name,
            ty,
            optional,
            span: join_spans(name_token.span, end),
        })
    }

    fn parse_type(&mut self) -> Result<TypeAst, ParseError> {
        let token = self.advance().clone();
        match token.kind {
            TokenKind::Ident(value) => match value.as_str() {
                "string" => Ok(TypeAst::String { span: token.span }),
                "number" => Ok(TypeAst::Number { span: token.span }),
                "boolean" => Ok(TypeAst::Boolean { span: token.span }),
                "null" => Ok(TypeAst::Null { span: token.span }),
                "any" => Ok(TypeAst::Any { span: token.span }),
                "array" => {
                    self.expect_kind(TokenKind::Less, "`<`")?;
                    let items = self.parse_type()?;
                    let end = self.expect_kind(TokenKind::Greater, "`>`")?.span;
                    Ok(TypeAst::Array {
                        items: Box::new(items),
                        span: join_spans(token.span, end),
                    })
                }
                "object" => {
                    let fields = self.parse_field_block()?;
                    Ok(TypeAst::Object {
                        fields,
                        span: join_spans(token.span, self.previous_span()),
                    })
                }
                _ => Err(ParseError::new("expected type", token.span)),
            },
            _ => Err(ParseError::new("expected type", token.span)),
        }
    }

    fn parse_agent_filter(&mut self) -> Result<Vec<String>, ParseError> {
        self.expect_kind(TokenKind::LBracket, "`[`")?;
        let mut agents = Vec::new();
        while !self.check_kind(&TokenKind::RBracket) {
            let token = self.advance().clone();
            match token.kind {
                TokenKind::String(value) | TokenKind::Ident(value) => agents.push(value),
                _ => return Err(ParseError::new("expected agent id", token.span)),
            }
            if !self.check_kind(&TokenKind::RBracket) {
                self.expect_kind(TokenKind::Comma, "`,`")?;
            }
        }
        self.expect_kind(TokenKind::RBracket, "`]`")?;
        Ok(agents)
    }

    fn parse_scope(&mut self) -> Result<ScopeAst, ParseError> {
        let token = self.advance().clone();
        let TokenKind::Ident(value) = token.kind else {
            return Err(ParseError::new("expected scope", token.span));
        };

        match value.as_str() {
            "before" => {
                let anchor = self.parse_path_string()?;
                Ok(ScopeAst::Before {
                    anchor,
                    span: join_spans(token.span, self.previous_span()),
                })
            }
            "within_steps" => {
                let number = self.expect_number_value("step window")?;
                let window = number.parse::<u64>().map_err(|_| {
                    ParseError::new("expected integer step window", self.previous_span())
                })?;
                Ok(ScopeAst::WithinSteps {
                    window,
                    anchor: "event.step".to_string(),
                    span: join_spans(token.span, self.previous_span()),
                })
            }
            "within_time" => {
                let window = self.expect_string_value("time window")?;
                Ok(ScopeAst::WithinTime {
                    window,
                    anchor: "event.metadata.timestamp".to_string(),
                    span: join_spans(token.span, self.previous_span()),
                })
            }
            _ => Err(ParseError::new("expected scope", token.span)),
        }
    }

    fn parse_count_compare(&mut self) -> Result<CountCompareAst, ParseError> {
        let op_token = self.advance().clone();
        let op = match op_token.kind {
            TokenKind::EqEq => CountCompareAstOp::Eq,
            TokenKind::NotEq => CountCompareAstOp::Neq,
            TokenKind::Greater => CountCompareAstOp::Gt,
            TokenKind::GreaterEq => CountCompareAstOp::Gte,
            TokenKind::Less => CountCompareAstOp::Lt,
            TokenKind::LessEq => CountCompareAstOp::Lte,
            _ => return Err(ParseError::new("expected count comparison", op_token.span)),
        };
        let right = self.parse_operand()?;
        let right_span = right.span();
        Ok(CountCompareAst {
            op,
            right,
            span: join_spans(op_token.span, right_span),
        })
    }

    fn parse_operand(&mut self) -> Result<OperandAst, ParseError> {
        let token = self.advance().clone();
        match token.kind {
            TokenKind::Ident(value) => {
                if self.check_kind(&TokenKind::Dot) {
                    self.parse_path_tail(value, token.span)
                } else {
                    Ok(OperandAst::Path {
                        path: value,
                        span: token.span,
                    })
                }
            }
            TokenKind::String(value) => Ok(OperandAst::constant(json!(value), token.span)),
            TokenKind::Number(value) => {
                let number = parse_json_number(&value)
                    .ok_or_else(|| ParseError::new("malformed number", token.span))?;
                Ok(OperandAst::constant(Value::Number(number), token.span))
            }
            TokenKind::True => Ok(OperandAst::constant(json!(true), token.span)),
            TokenKind::False => Ok(OperandAst::constant(json!(false), token.span)),
            TokenKind::Null => Ok(OperandAst::constant(Value::Null, token.span)),
            TokenKind::LBracket => self.parse_array_const(token.span),
            _ => Err(ParseError::new("expected operand", token.span)),
        }
    }

    fn parse_array_const(&mut self, start: SourceSpan) -> Result<OperandAst, ParseError> {
        let mut values = Vec::new();
        while !self.check_kind(&TokenKind::RBracket) {
            let operand = self.parse_operand()?;
            let OperandAst::Const { value, .. } = operand else {
                return Err(ParseError::new(
                    "array constants may only contain constants",
                    operand.span(),
                ));
            };
            values.push(value);
            if !self.check_kind(&TokenKind::RBracket) {
                self.expect_kind(TokenKind::Comma, "`,`")?;
            }
        }
        let end = self.expect_kind(TokenKind::RBracket, "`]`")?.span;
        Ok(OperandAst::constant(
            Value::Array(values),
            join_spans(start, end),
        ))
    }

    fn parse_path_tail(
        &mut self,
        first: String,
        start: SourceSpan,
    ) -> Result<OperandAst, ParseError> {
        let mut path = first;
        while self.match_kind(&TokenKind::Dot) {
            path.push('.');
            path.push_str(&self.expect_ident_value("path segment")?);
        }
        Ok(OperandAst::Path {
            path,
            span: join_spans(start, self.previous_span()),
        })
    }

    fn parse_path_string(&mut self) -> Result<String, ParseError> {
        let operand = self.parse_operand()?;
        match operand {
            OperandAst::Path { path, .. } => Ok(path),
            OperandAst::Const { span, .. } => Err(ParseError::new("expected path", span)),
        }
    }

    fn parse_on_effect(&mut self) -> Result<(String, SourceEffect, SourceSpan), ParseError> {
        let start = self.expect_ident_word("on")?.span;
        let target = self.expect_ident_value("effect target")?;
        let effect = self.parse_effect()?;
        Ok((target, effect, join_spans(start, self.previous_span())))
    }

    fn parse_runtime_decision(&mut self) -> Result<RuntimeDecisionAst, ParseError> {
        let token = self.advance().clone();
        let TokenKind::Ident(value) = token.kind else {
            return Err(ParseError::new("expected runtime decision", token.span));
        };
        match value.as_str() {
            "allow" => Ok(RuntimeDecisionAst::Allow),
            "block" => Ok(RuntimeDecisionAst::Block),
            "warn" => Ok(RuntimeDecisionAst::Warn),
            _ => Err(ParseError::new("expected runtime decision", token.span)),
        }
    }

    fn parse_effect(&mut self) -> Result<SourceEffect, ParseError> {
        let token = self.advance().clone();
        let TokenKind::Ident(value) = token.kind else {
            return Err(ParseError::new("expected effect", token.span));
        };
        match value.as_str() {
            "allow" => Ok(SourceEffect::Allow),
            "block" => Ok(SourceEffect::Block),
            "warn" => Ok(SourceEffect::Warn),
            "require_human_approval" => Ok(SourceEffect::RequireHumanApproval),
            _ => Err(ParseError::new("expected effect", token.span)),
        }
    }

    fn parse_status(&mut self) -> Result<SourceStatus, ParseError> {
        let token = self.advance().clone();
        let TokenKind::Ident(value) = token.kind else {
            return Err(ParseError::new("expected status", token.span));
        };
        match value.as_str() {
            "proposed" => Ok(SourceStatus::Proposed),
            "completed" => Ok(SourceStatus::Completed),
            "failed" => Ok(SourceStatus::Failed),
            _ => Err(ParseError::new("expected status", token.span)),
        }
    }

    fn parse_quantifier(&mut self) -> Result<SourceQuantifier, ParseError> {
        let token = self.advance().clone();
        let TokenKind::Ident(value) = token.kind else {
            return Err(ParseError::new("expected quantifier", token.span));
        };
        match value.as_str() {
            "exists" => Ok(SourceQuantifier::Exists),
            "none" => Ok(SourceQuantifier::None),
            "forall" => Ok(SourceQuantifier::Forall),
            "count" => Ok(SourceQuantifier::Count),
            _ => Err(ParseError::new("expected quantifier", token.span)),
        }
    }

    fn parse_predicate_op(&mut self) -> Result<SourcePredicateOp, ParseError> {
        let token = self.advance().clone();
        match token.kind {
            TokenKind::EqEq => Ok(SourcePredicateOp::Eq),
            TokenKind::NotEq => Ok(SourcePredicateOp::Neq),
            TokenKind::Greater => Ok(SourcePredicateOp::Gt),
            TokenKind::GreaterEq => Ok(SourcePredicateOp::Gte),
            TokenKind::Less => Ok(SourcePredicateOp::Lt),
            TokenKind::LessEq => Ok(SourcePredicateOp::Lte),
            TokenKind::Ident(value) => match value.as_str() {
                "in" => Ok(SourcePredicateOp::In),
                "not_in" => Ok(SourcePredicateOp::NotIn),
                "exists" => Ok(SourcePredicateOp::Exists),
                "not_exists" => Ok(SourcePredicateOp::NotExists),
                _ => Err(ParseError::new("expected predicate operator", token.span)),
            },
            _ => Err(ParseError::new("expected predicate operator", token.span)),
        }
    }

    fn expect_ident_word(&mut self, expected: &str) -> Result<Token, ParseError> {
        let token = self.advance().clone();
        match &token.kind {
            TokenKind::Ident(value) if value == expected => Ok(token),
            _ => Err(ParseError::new(
                format!("expected `{expected}`"),
                token.span,
            )),
        }
    }

    fn expect_ident_value(&mut self, label: &str) -> Result<String, ParseError> {
        let token = self.advance().clone();
        match token.kind {
            TokenKind::Ident(value) => Ok(value),
            _ => Err(ParseError::new(format!("expected {label}"), token.span)),
        }
    }

    fn expect_string_value(&mut self, label: &str) -> Result<String, ParseError> {
        let token = self.advance().clone();
        match token.kind {
            TokenKind::String(value) => Ok(value),
            _ => Err(ParseError::new(format!("expected {label}"), token.span)),
        }
    }

    fn expect_number_value(&mut self, label: &str) -> Result<String, ParseError> {
        let token = self.advance().clone();
        match token.kind {
            TokenKind::Number(value) => Ok(value),
            _ => Err(ParseError::new(format!("expected {label}"), token.span)),
        }
    }

    fn expect_kind(&mut self, expected: TokenKind, label: &str) -> Result<Token, ParseError> {
        let token = self.advance().clone();
        if token.kind == expected {
            Ok(token)
        } else {
            Err(ParseError::new(format!("expected {label}"), token.span))
        }
    }

    fn match_kind(&mut self, expected: &TokenKind) -> bool {
        if self.check_kind(expected) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn check_ident(&self, expected: &str) -> bool {
        matches!(&self.current().kind, TokenKind::Ident(value) if value == expected)
    }

    fn check_kind(&self, expected: &TokenKind) -> bool {
        self.current().kind == *expected
    }

    fn at_eof(&self) -> bool {
        matches!(self.current().kind, TokenKind::Eof)
    }

    fn current(&self) -> &Token {
        self.tokens
            .get(self.index)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn advance(&mut self) -> &Token {
        let index = self.index;
        if !self.at_eof() {
            self.index += 1;
        }
        &self.tokens[index]
    }

    fn previous_span(&self) -> SourceSpan {
        if self.index == 0 {
            self.current().span
        } else {
            self.tokens[self.index - 1].span
        }
    }

    fn error_current(&self, message: impl Into<String>) -> ParseError {
        ParseError::new(message, self.current().span)
    }

    fn error_previous(&self, message: impl Into<String>) -> ParseError {
        ParseError::new(message, self.previous_span())
    }
}

fn parse_json_number(value: &str) -> Option<Number> {
    if value.contains('.') {
        value.parse::<f64>().ok().and_then(Number::from_f64)
    } else {
        value.parse::<i64>().ok().map(Number::from)
    }
}

fn join_spans(start: SourceSpan, end: SourceSpan) -> SourceSpan {
    SourceSpan::new(start.start, end.end, start.line, start.column)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{RuntimeDecision, SchemaTypeIr};

    fn ctx() -> LoweringContext {
        LoweringContext {
            policy_bundle_id: "bundle_v1".to_string(),
            version: "0.1.0".to_string(),
            environment_id: "env_v1".to_string(),
        }
    }

    fn full_contract_source() -> &'static str {
        r#"
        tool send_refund {
          args {
            case_id: string
            customer_id: string
            amount: number
            verification_id: string?
          }

          result {
            refund_id: string
            status: string
          }
        }

        tool verify_refund_candidate {
          args {
            case_id: string
            customer_id: string
          }

          result {
            eligible: boolean
            verification_id: string
          }
        }

        env {
          max_refund_amount: number
        }

        agents {
          support_agent
          compliance_agent
        }

        runtime {
          unmatched_tool: block
          malformed_event: block
        }

        policy refund_requires_verification {
          description "Developer note"

          when send_refund proposed

          require exists before event.step {
            agents ["support_agent", "compliance_agent"]
            match verify_refund_candidate completed
            where candidate.args.case_id == event.args.case_id
            where candidate.result.eligible == true
            where event.args.verification_id exists
          }

          on pass allow
          on fail block
        }
        "#
    }

    #[test]
    fn parses_tool_declaration_with_optional_field() {
        let ast = parse_sensys(
            r#"
            tool send_refund {
              args { verification_id: string? }
              result { refund_id: string }
            }
            "#,
        )
        .unwrap();

        assert_eq!(ast.tools.len(), 1);
        assert_eq!(ast.tools[0].name, "send_refund");
        assert!(ast.tools[0].args[0].optional);
    }

    #[test]
    fn parses_env_agents_and_runtime_blocks() {
        let ast = parse_sensys(
            r#"
            env { max_refund_amount: number }
            agents { support_agent compliance_agent }
            runtime { unmatched_tool: warn malformed_event: block }
            "#,
        )
        .unwrap();

        assert_eq!(ast.env.unwrap().fields[0].name, "max_refund_amount");
        assert_eq!(ast.agents.unwrap().agent_ids.len(), 2);
        assert_eq!(
            ast.runtime.unwrap().unmatched_tool,
            RuntimeDecisionAst::Warn
        );
    }

    #[test]
    fn parses_refund_policy_with_description_and_requirement() {
        let ast = parse_sensys(
            r#"
            policy refund_requires_verification {
              description "Developer note"
              when send_refund proposed
              require exists before event.step {
                match verify_refund_candidate completed
                where candidate.result.eligible == true
              }
              on pass allow
              on fail block
            }
            "#,
        )
        .unwrap();

        assert_eq!(ast.policies.len(), 1);
        assert_eq!(
            ast.policies[0].description.as_ref().unwrap().value,
            "Developer note"
        );
        assert_eq!(ast.policies[0].requirements.len(), 1);
    }

    #[test]
    fn parses_count_requirement_with_compare() {
        let ast = parse_sensys(
            r#"
            policy max_failed_logins {
              when login proposed
              require count before event.step < 5 {
                match login_attempt completed
                where candidate.result.success == false
              }
              on pass allow
              on fail block
            }
            "#,
        )
        .unwrap();

        assert!(ast.policies[0].requirements[0].count_compare.is_some());
    }

    #[test]
    fn parses_full_contract_and_lowers_to_compiled_bundle() {
        let compiled = compile_sensys_source(full_contract_source(), ctx()).unwrap();

        assert_eq!(compiled.tool_registry.tools.len(), 2);
        assert_eq!(
            compiled.tool_registry.tools[0].args[3].ty,
            SchemaTypeIr::String
        );
        assert!(compiled.tool_registry.tools[0].args[3].optional);
        assert!(compiled.env_schema.is_some());
        assert_eq!(compiled.agent_registry.agent_ids.len(), 2);
        assert_eq!(
            compiled.runtime_defaults.unmatched_tool,
            RuntimeDecision::Block
        );
        assert_eq!(compiled.policy_bundle.policies.len(), 1);
    }

    #[test]
    fn reports_parse_error_for_missing_when() {
        let err = parse_sensys(
            r#"
            policy bad {
              on pass allow
              on fail block
            }
            "#,
        )
        .unwrap_err();

        assert!(err.message.contains("missing `when`"));
    }
}
