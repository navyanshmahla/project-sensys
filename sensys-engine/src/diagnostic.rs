//! Compiler errors, rustc-style rendering and "did you mean" suggestions.
use crate::span::SourceSpan;
use std::fmt;

/// Extra guidance attached to an error: `help` lines, and notes that point at
/// other places in the source (for example, where an unclosed `{` opened).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hints {
    pub help: Vec<String>,
    pub notes: Vec<(String, SourceSpan)>,
}

impl Hints {
    pub fn is_empty(&self) -> bool {
        self.help.is_empty() && self.notes.is_empty()
    }
}

macro_rules! error_type {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq)]
        pub struct $name {
            pub message: String,
            pub span: SourceSpan,
            pub hints: Hints,
        }

        impl $name {
            pub fn new(message: impl Into<String>, span: SourceSpan) -> Self {
                Self { message: message.into(), span, hints: Hints::default() }
            }

            pub fn help(mut self, help: impl Into<String>) -> Self {
                self.hints.help.push(help.into());
                self
            }

            /// Adds `help` when there is one.
            pub fn maybe_help(mut self, help: Option<String>) -> Self {
                self.hints.help.extend(help);
                self
            }

            pub fn note(mut self, note: impl Into<String>, span: SourceSpan) -> Self {
                self.hints.notes.push((note.into(), span));
                self
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}:{}: {}", self.span.line, self.span.column, self.message)?;
                for h in &self.hints.help {
                    write!(f, " (help: {h})")?;
                }
                Ok(())
            }
        }

        impl std::error::Error for $name {}

        impl From<$name> for Diagnostic {
            fn from(e: $name) -> Self {
                Diagnostic { severity: Severity::Error, message: e.message, span: e.span, hints: e.hints }
            }
        }
    };
}

error_type!(LexError);
error_type!(ParseError);
error_type!(SemanticError);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// One message for the user, with where it happened and what to do about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub message: String,
    pub span: SourceSpan,
    pub hints: Hints,
}

impl Diagnostic {
    /// Renders like rustc:
    ///
    /// ```text
    /// error: unknown field `ammount` in `event.args`
    ///  --> refunds.sensys:5:46
    ///   |
    /// 5 | REQUIRE event.args.ammount > 5
    ///   |         ^^^^^^^^^^^^^^^^^^
    ///   = help: did you mean `amount`?
    /// ```
    pub fn render(&self, source: &str, path: &str) -> String {
        let label = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let mut out = format!("{label}: {}\n", self.message);
        out.push_str(&snippet(source, path, self.span));
        let gutter = " ".repeat(self.span.line.to_string().len());
        for h in &self.hints.help {
            out.push_str(&format!("{gutter} = help: {h}\n"));
        }
        for (note, span) in &self.hints.notes {
            out.push_str(&format!("{gutter} = note: {note}\n"));
            out.push_str(&snippet(source, path, *span));
        }
        out
    }
}

impl From<crate::frontend::LowerError> for Diagnostic {
    fn from(e: crate::frontend::LowerError) -> Self {
        Diagnostic { severity: Severity::Error, message: e.message, span: e.span, hints: Hints::default() }
    }
}

/// Renders every diagnostic, a blank line between them, then a summary line.
pub fn render_diagnostics(diagnostics: &[Diagnostic], source: &str, path: &str) -> String {
    let mut out = String::new();
    for d in diagnostics {
        out.push_str(&d.render(source, path));
        out.push('\n');
    }
    let errors = diagnostics.iter().filter(|d| d.severity == Severity::Error).count();
    if errors > 0 {
        let s = if errors == 1 { "" } else { "s" };
        out.push_str(&format!("error: could not compile `{path}` ({errors} error{s})\n"));
    }
    out
}

/// ` --> path:line:col`, the source line and a caret underline.
fn snippet(source: &str, path: &str, span: SourceSpan) -> String {
    let line_no = span.line.max(1);
    let gutter = " ".repeat(line_no.to_string().len());
    let mut out = format!("{gutter}--> {path}:{line_no}:{}\n", span.column.max(1));
    let line_start = source
        .split_inclusive('\n')
        .take(line_no - 1)
        .map(str::len)
        .sum::<usize>()
        .min(source.len());
    let line = source[line_start..].lines().next().unwrap_or("");
    let line_end = line_start + line.len();
    let start = span.start.clamp(line_start, line_end);
    let end = span.end.clamp(start, line_end);
    let width = |s: &str| s.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>();
    let shown: String = line.chars().map(|c| if c == '\t' { "    ".to_string() } else { c.to_string() }).collect();
    let pad = width(&source[line_start..start]);
    let marks = width(&source[start..end]).max(1);
    out.push_str(&format!("{gutter} |\n{line_no} | {shown}\n{gutter} | {}{}\n", " ".repeat(pad), "^".repeat(marks)));
    out
}

/// Optimal string alignment distance (Levenshtein plus adjacent swaps).
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// The candidate `word` most likely meant: a case-insensitive match first,
/// otherwise the closest within a third of the word's length (at least one
/// edit). Ties go to the alphabetically first candidate, so suggestions are
/// deterministic.
pub fn closest<'a>(word: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let candidates: Vec<&str> = candidates.into_iter().filter(|c| *c != word).collect();
    let mut sorted = candidates.clone();
    sorted.sort_unstable();
    if let Some(c) = sorted.iter().find(|c| c.eq_ignore_ascii_case(word)) {
        return Some(c);
    }
    let limit = (word.chars().count().max(3)) / 3;
    let near = sorted
        .iter()
        .map(|c| (distance(&word.to_lowercase(), &c.to_lowercase()), *c))
        .filter(|(d, _)| *d <= limit)
        .min()
        .map(|(_, c)| c);
    // A truncated or extended name: `refund` for `refund_id`.
    near.or_else(|| {
        sorted
            .iter()
            .filter(|c| word.len() >= 3 && c.len() >= 3 && (c.starts_with(word) || word.starts_with(*c)))
            .min_by_key(|c| (c.len().abs_diff(word.len()), **c))
            .copied()
    })
}

/// `did you mean `x`?`, or the full list when it is short and nothing is close.
pub fn suggestion<'a>(word: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let candidates: Vec<&str> = candidates.into_iter().collect();
    if let Some(c) = closest(word, candidates.iter().copied()) {
        return Some(format!("did you mean `{c}`?"));
    }
    let mut sorted = candidates;
    sorted.sort_unstable();
    sorted.dedup();
    match sorted.len() {
        0 => None,
        1..=8 => Some(format!(
            "expected one of: {}",
            sorted.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(", ")
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_close_names_deterministically() {
        assert_eq!(closest("ammount", ["amount", "case_id"]), Some("amount"));
        assert_eq!(closest("FIAL", ["PASS", "FAIL", "MISSING", "ERROR"]), Some("FAIL"));
        assert_eq!(closest("when", ["WHEN", "WHERE"]), Some("WHEN"));
        assert_eq!(closest("strng", ["string", "number"]), Some("string"));
        assert_eq!(closest("xyz", ["amount"]), None);
        assert_eq!(closest("ab", ["xy"]), None);
        assert_eq!(closest("abcd", ["abce", "abcf"]), Some("abce"));
        assert_eq!(closest("refund", ["refund_id", "amount"]), Some("refund_id"));
        assert_eq!(suggestion("zzz", ["b", "a"]).as_deref(), Some("expected one of: `a`, `b`"));
    }

    #[test]
    fn renders_a_caret_under_the_span() {
        let source = "SENSYS 1\nREQUIRE event.args.ammount > 5\n";
        let d: Diagnostic = ParseError::new("unknown field `ammount`", SourceSpan::new(17, 35, 2, 9))
            .help("did you mean `amount`?")
            .into();
        assert_eq!(
            d.render(source, "p.sensys"),
            "error: unknown field `ammount`\n --> p.sensys:2:9\n  |\n2 | REQUIRE event.args.ammount > 5\n  |         ^^^^^^^^^^^^^^^^^^\n  = help: did you mean `amount`?\n"
        );
    }
}
