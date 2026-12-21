//! Source excerpts for findings, from the origins front ends record in the
//! core IR. A program without origins (hand-built, or from an older
//! artifact) gets findings without excerpts.
use super::report::SourceRef;
use crate::core_ir::ir::{CoreProgram, Origin, RuleOrigins};
use std::collections::BTreeMap;

pub(crate) struct Sources<'a> {
    rules: BTreeMap<&'a str, &'a RuleOrigins>,
    tools: BTreeMap<&'a str, &'a Origin>,
}

fn source_ref(policy: &str, origin: &Origin, prefix: &str) -> SourceRef {
    SourceRef {
        policy: policy.into(),
        file: origin.file.clone(),
        line: origin.line,
        column: origin.column,
        text: format!("{prefix}{}", origin.text),
    }
}

impl<'a> Sources<'a> {
    pub fn new(program: &'a CoreProgram) -> Self {
        let rules = program
            .rules
            .iter()
            .filter_map(|r| Some((r.id.as_str(), r.origins.as_ref()?)))
            .collect();
        let mut tools = BTreeMap::new();
        for kind in &program.event_kinds {
            for variant in &kind.variants {
                if let Some(origin) = &variant.origin {
                    tools.entry(variant.key.as_str()).or_insert(origin);
                }
            }
        }
        Self { rules, tools }
    }

    pub fn refs(&self, policy: &str, filters: bool, requirements: bool) -> Vec<SourceRef> {
        let Some(o) = self.rules.get(policy) else { return Vec::new() };
        let mut out = Vec::new();
        if filters {
            out.extend(o.filters.iter().map(|f| source_ref(policy, f, "WHERE ")));
        }
        if requirements {
            out.extend(o.checks.iter().map(|c| source_ref(policy, c, "REQUIRE ")));
        }
        out
    }

    /// The `i`th WHERE filter (`filter`) or REQUIRE.
    pub fn check(&self, policy: &str, filter: bool, i: usize) -> Vec<SourceRef> {
        let Some(o) = self.rules.get(policy) else { return Vec::new() };
        let (list, prefix) = if filter { (&o.filters, "WHERE ") } else { (&o.checks, "REQUIRE ") };
        list.get(i).map(|x| source_ref(policy, x, prefix)).into_iter().collect()
    }

    pub fn binding(&self, policy: &str, name: &str) -> Vec<SourceRef> {
        self.rules
            .get(policy)
            .and_then(|o| o.lets.get(name))
            .map(|x| source_ref(policy, x, ""))
            .into_iter()
            .collect()
    }

    pub fn tool(&self, name: &str) -> Vec<SourceRef> {
        self.tools.get(name).map(|x| source_ref("", x, "")).into_iter().collect()
    }

    pub fn decl(&self, policy: &str) -> Vec<SourceRef> {
        self.rules
            .get(policy)
            .and_then(|o| o.rule.as_ref())
            .map(|x| source_ref(policy, x, ""))
            .into_iter()
            .collect()
    }

    /// The `ON PASS` and `ON FAIL` clauses.
    pub fn effects(&self, policy: &str) -> Vec<SourceRef> {
        let Some(o) = self.rules.get(policy) else { return Vec::new() };
        [&o.pass, &o.fail]
            .into_iter()
            .flatten()
            .map(|x| source_ref(policy, x, ""))
            .collect()
    }
}
