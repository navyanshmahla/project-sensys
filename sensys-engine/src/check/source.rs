//! Source excerpts for findings. PolicyIR carries no spans, so the source is
//! parsed again; lowering keeps policies, filters and requirements 1:1 and in
//! order, so the AST's spans line up with the IR by index.
use super::report::SourceRef;
use crate::frontend::{ast::ProgramAst, parse_sensys};
use crate::span::SourceSpan;
use std::collections::BTreeMap;

struct PolicySource {
    decl: SourceRef,
    filters: Vec<SourceRef>,
    requirements: Vec<SourceRef>,
    on_pass: SourceRef,
    on_fail: SourceRef,
}

pub(crate) struct Sources {
    policies: BTreeMap<String, PolicySource>,
}

impl Sources {
    pub fn parse(source: &str) -> Option<Self> {
        let ast: ProgramAst = parse_sensys(source).ok()?;
        let mut policies = BTreeMap::new();
        for p in &ast.policies {
            let at = |span: SourceSpan, prefix: &str| SourceRef {
                policy: p.id.clone(),
                line: span.line,
                column: span.column,
                text: format!("{prefix}{}", excerpt(source, span)),
            };
            policies.insert(
                p.id.clone(),
                PolicySource {
                    decl: at(p.span, ""),
                    filters: p.trigger.filters.iter().map(|f| at(f.span, "WHERE ")).collect(),
                    requirements: p.requirements.iter().map(|r| at(r.span, "REQUIRE ")).collect(),
                    on_pass: at(p.effects.on_pass_span, ""),
                    on_fail: at(p.effects.on_fail_span, ""),
                },
            );
        }
        Some(Self { policies })
    }

    pub fn refs(&self, policy: &str, filters: bool, requirements: bool) -> Vec<SourceRef> {
        let Some(p) = self.policies.get(policy) else { return Vec::new() };
        let mut out = Vec::new();
        if filters {
            out.extend(p.filters.iter().cloned());
        }
        if requirements {
            out.extend(p.requirements.iter().cloned());
        }
        out
    }

    pub fn decl(&self, policy: &str) -> Vec<SourceRef> {
        self.policies.get(policy).map(|p| vec![p.decl.clone()]).unwrap_or_default()
    }

    /// The `ON PASS` and `ON FAIL` clauses.
    pub fn effects(&self, policy: &str) -> Vec<SourceRef> {
        self.policies.get(policy).map(|p| vec![p.on_pass.clone(), p.on_fail.clone()]).unwrap_or_default()
    }
}

/// The spanned text on one line, whitespace collapsed (the first line only
/// for multi-line spans).
fn excerpt(source: &str, span: SourceSpan) -> String {
    let text = source.get(span.start..span.end).unwrap_or("");
    let first = text.lines().next().unwrap_or("");
    let mut out = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.trim_end().contains('\n') {
        out.push_str(" ...");
    }
    out
}
