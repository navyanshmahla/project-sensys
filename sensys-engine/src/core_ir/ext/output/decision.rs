//! `decision`: allow < warn < require_human_approval < block. The most
//! severe emitted value wins; with none emitted, the declared default.

use crate::core_ir::ext::{CombineProps, OutputKind};
use crate::optimizer::reference::Value;
use crate::core_ir::ir::{DecisionIr, TypeIr};

pub(crate) struct Decision;

const ORDER: [&str; 4] = ["allow", "warn", "require_human_approval", "block"];

fn severity(value: &Value) -> Option<usize> {
    match value {
        Value::String(s) => ORDER.iter().position(|d| d == s),
        _ => None,
    }
}

/// The value of a PolicyIR decision.
pub(crate) fn value(decision: DecisionIr) -> &'static str {
    match decision {
        DecisionIr::Allow => ORDER[0],
        DecisionIr::Warn => ORDER[1],
        DecisionIr::RequireHumanApproval => ORDER[2],
        DecisionIr::Block => ORDER[3],
    }
}

impl OutputKind for Decision {
    fn name(&self) -> &'static str {
        "decision"
    }

    fn value_type(&self) -> TypeIr {
        TypeIr::String
    }

    fn validate(&self, value: &Value) -> Result<(), String> {
        severity(value)
            .map(|_| ())
            .ok_or_else(|| format!("a decision is one of {}", ORDER.join(", ")))
    }

    fn combine(&self, emitted: &[Value], default: &Value) -> Value {
        let mut best: Option<(usize, &Value)> = None;
        for value in emitted {
            let Some(s) = severity(value) else { continue };
            if best.is_none_or(|(previous, _)| s > previous) {
                best = Some((s, value));
            }
        }
        best.map_or_else(|| default.clone(), |(_, v)| v.clone())
    }

    fn severity(&self, value: &Value) -> Option<i64> {
        severity(value).map(|s| s as i64)
    }

    fn render(&self, value: &Value) -> String {
        match value {
            Value::String(s) => s.to_uppercase(),
            other => format!("{other:?}"),
        }
    }

    fn props(&self) -> CombineProps {
        CombineProps {
            commutative: true,
            associative: true,
            idempotent: true,
        }
    }
}
