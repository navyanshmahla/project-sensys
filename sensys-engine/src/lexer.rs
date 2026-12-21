use crate::span::SourceSpan;
use crate::diagnostic::LexError;

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Ident(String),
    String(String),
    Number(String),
    True,
    False,
    Null,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Less,
    Greater,
    LessEq,
    GreaterEq,
    EqEq,
    NotEq,
    Colon,
    Comma,
    Dot,
    Question,
    LParen,
    RParen,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    Eof,
}

pub fn lex_sensys(source: &str) -> Result<Vec<Token>, LexError> {
    Lexer::new(source).lex()
}

struct Lexer<'a> {
    source: &'a str,
    chars: Vec<(usize, char)>,
    index: usize,
    line: usize,
    column: usize,
}

impl<'a> Lexer<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            chars: source.char_indices().collect(),
            index: 0,
            line: 1,
            column: 1,
        }
    }

    fn lex(mut self) -> Result<Vec<Token>, LexError> {
        let mut tokens = Vec::new();

        while let Some(ch) = self.peek_char() {
            match ch {
                c if c.is_whitespace() => {
                    self.advance();
                }
                '#' => self.skip_comment(),
                '{' => tokens.push(self.single(TokenKind::LBrace)),
                '}' => tokens.push(self.single(TokenKind::RBrace)),
                '[' => tokens.push(self.single(TokenKind::LBracket)),
                ']' => tokens.push(self.single(TokenKind::RBracket)),
                ':' => tokens.push(self.single(TokenKind::Colon)),
                ',' => tokens.push(self.single(TokenKind::Comma)),
                '.' => tokens.push(self.single(TokenKind::Dot)),
                '?' => tokens.push(self.single(TokenKind::Question)),
                '(' => tokens.push(self.single(TokenKind::LParen)),
                ')' => tokens.push(self.single(TokenKind::RParen)),
                '+' => tokens.push(self.single(TokenKind::Plus)),
                '-' => tokens.push(self.single(TokenKind::Minus)),
                '*' => tokens.push(self.single(TokenKind::Star)),
                '/' => tokens.push(self.single(TokenKind::Slash)),
                '%' => tokens.push(self.single(TokenKind::Percent)),
                '=' => tokens.push(self.equal()),
                '!' => tokens.push(self.maybe_two('=', TokenKind::NotEq, "expected `!=`")?),
                '>' => tokens.push(self.greater()),
                '<' => tokens.push(self.less()),
                '"' => tokens.push(self.string()?),
                c if c.is_ascii_digit() => tokens.push(self.number()),
                c if is_ident_start(c) => tokens.push(self.ident()),
                _ => {
                    let span = self.current_span();
                    let help = match ch {
                        '&' => Some("SenSys uses `AND` for logical and"),
                        '|' => Some("SenSys uses `OR` for logical or"),
                        ';' => Some("statements need no `;`"),
                        '\'' => Some("strings use double quotes: \"...\""),
                        _ => None,
                    };
                    return Err(LexError::new(format!("invalid character `{ch}`"), span)
                        .maybe_help(help.map(str::to_string)));
                }
            }
        }

        tokens.push(Token {
            kind: TokenKind::Eof,
            span: self.current_span(),
        });
        Ok(tokens)
    }

    fn peek_char(&self) -> Option<char> {
        self.chars.get(self.index).map(|(_, ch)| *ch)
    }

    fn advance(&mut self) -> Option<(usize, char, usize, usize)> {
        let (byte, ch) = *self.chars.get(self.index)?;
        let line = self.line;
        let column = self.column;
        self.index += 1;
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some((byte, ch, line, column))
    }

    fn current_span(&self) -> SourceSpan {
        let start = self
            .chars
            .get(self.index)
            .map(|(byte, _)| *byte)
            .unwrap_or(self.source.len());
        SourceSpan::new(start, start, self.line, self.column)
    }

    fn span_from(&self, start: usize, line: usize, column: usize) -> SourceSpan {
        let end = self
            .chars
            .get(self.index)
            .map(|(byte, _)| *byte)
            .unwrap_or(self.source.len());
        SourceSpan::new(start, end, line, column)
    }

    fn single(&mut self, kind: TokenKind) -> Token {
        let (start, _, line, column) = self.advance().unwrap();
        Token {
            kind,
            span: self.span_from(start, line, column),
        }
    }

    fn maybe_two(
        &mut self,
        second: char,
        kind: TokenKind,
        message: &'static str,
    ) -> Result<Token, LexError> {
        let (start, _, line, column) = self.advance().unwrap();
        if self.peek_char() == Some(second) {
            self.advance();
            Ok(Token {
                kind,
                span: self.span_from(start, line, column),
            })
        } else {
            let error = LexError::new(message, SourceSpan::new(start, start + 1, line, column));
            Err(if kind == TokenKind::NotEq {
                error.help("SenSys uses `NOT` for negation and `!=` for inequality")
            } else {
                error
            })
        }
    }

    fn greater(&mut self) -> Token {
        let (start, _, line, column) = self.advance().unwrap();
        let kind = if self.peek_char() == Some('=') {
            self.advance();
            TokenKind::GreaterEq
        } else {
            TokenKind::Greater
        };
        Token {
            kind,
            span: self.span_from(start, line, column),
        }
    }

    fn equal(&mut self) -> Token {
        let (start, _, line, column) = self.advance().unwrap();
        let kind = if self.peek_char() == Some('=') {
            self.advance();
            TokenKind::EqEq
        } else {
            TokenKind::Eq
        };
        Token {
            kind,
            span: self.span_from(start, line, column),
        }
    }

    fn less(&mut self) -> Token {
        let (start, _, line, column) = self.advance().unwrap();
        let kind = if self.peek_char() == Some('=') {
            self.advance();
            TokenKind::LessEq
        } else {
            TokenKind::Less
        };
        Token {
            kind,
            span: self.span_from(start, line, column),
        }
    }

    fn skip_comment(&mut self) {
        while let Some(ch) = self.peek_char() {
            self.advance();
            if ch == '\n' {
                break;
            }
        }
    }

    fn ident(&mut self) -> Token {
        let (start, _, line, column) = self.advance().unwrap();
        while self.peek_char().is_some_and(is_ident_continue) {
            self.advance();
        }
        let span = self.span_from(start, line, column);
        let text = self.source[span.start..span.end].to_string();
        let kind = match text.as_str() {
            "true" => TokenKind::True,
            "false" => TokenKind::False,
            "null" => TokenKind::Null,
            _ => TokenKind::Ident(text),
        };
        Token { kind, span }
    }

    fn number(&mut self) -> Token {
        let (start, _, line, column) = self.advance().unwrap();
        while self.peek_char().is_some_and(|ch| ch.is_ascii_digit()) {
            self.advance();
        }
        if self.peek_char() == Some('.') {
            self.advance();
            while self.peek_char().is_some_and(|ch| ch.is_ascii_digit()) {
                self.advance();
            }
        }
        let span = self.span_from(start, line, column);
        Token {
            kind: TokenKind::Number(self.source[span.start..span.end].to_string()),
            span,
        }
    }

    fn string(&mut self) -> Result<Token, LexError> {
        let (start, _, line, column) = self.advance().unwrap();
        let mut value = String::new();

        while let Some(ch) = self.peek_char() {
            if ch == '"' {
                self.advance();
                return Ok(Token {
                    kind: TokenKind::String(value),
                    span: self.span_from(start, line, column),
                });
            }

            if ch == '\\' {
                self.advance();
                let Some(escaped) = self.peek_char() else {
                    break;
                };
                self.advance();
                value.push(match escaped {
                    '"' => '"',
                    '\\' => '\\',
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => other,
                });
            } else {
                self.advance();
                value.push(ch);
            }
        }

        Err(LexError::new(
            "unterminated string",
            SourceSpan::new(start, self.source.len(), line, column),
        ))
    }
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_'
}

fn is_ident_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_full_contract_fragments() {
        let tokens = lex_sensys(
            r#"
            tool send_refund { args { amount: number } }
            policy p { when send_refund proposed on pass allow on fail block }
            "#,
        )
        .unwrap();

        assert!(tokens
            .iter()
            .any(|token| { matches!(&token.kind, TokenKind::Ident(value) if value == "tool") }));
        assert!(tokens
            .iter()
            .any(|token| matches!(token.kind, TokenKind::LBrace)));
        assert!(tokens
            .iter()
            .any(|token| matches!(token.kind, TokenKind::Colon)));
    }

    #[test]
    fn preserves_string_span() {
        let tokens = lex_sensys(r#"description "hello""#).unwrap();
        let string = tokens
            .iter()
            .find(|token| matches!(token.kind, TokenKind::String(_)))
            .unwrap();

        assert_eq!(string.span.line, 1);
        assert_eq!(string.span.column, 13);
    }

    #[test]
    fn rejects_unterminated_string() {
        let err = lex_sensys(r#""oops"#).unwrap_err();

        assert!(err.message.contains("unterminated"));
    }

    #[test]
    fn rejects_invalid_character() {
        let err = lex_sensys("@").unwrap_err();

        assert!(err.message.contains("invalid character"));
    }
}
