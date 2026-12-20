//! Source locations shared by the lexer, parser and diagnostics.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceSpan {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub column: usize,
}

impl SourceSpan {
    pub const fn new(start: usize, end: usize, line: usize, column: usize) -> Self {
        Self {
            start,
            end,
            line,
            column,
        }
    }

    pub const fn synthetic() -> Self {
        Self::new(0, 0, 0, 0)
    }
}

/// The spanned text on one line, whitespace collapsed (the first line only
/// for multi-line spans, marked with `...`).
pub fn excerpt(source: &str, span: SourceSpan) -> String {
    let text = source.get(span.start..span.end).unwrap_or("");
    let first = text.lines().next().unwrap_or("");
    let mut out = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.trim_end().contains('\n') {
        out.push_str(" ...");
    }
    out
}
