use serde::{Deserialize, Serialize};

pub const KEYWORD_POLICY: &str = "policy";
pub const KEYWORD_TOOL: &str = "tool";
pub const KEYWORD_ARGS: &str = "args";
pub const KEYWORD_RESULT: &str = "result";
pub const KEYWORD_ENV: &str = "env";
pub const KEYWORD_RUNTIME: &str = "runtime";
pub const KEYWORD_DESCRIPTION: &str = "description";
pub const KEYWORD_WHEN: &str = "when";
pub const KEYWORD_REQUIRE: &str = "require";
pub const KEYWORD_AGENTS: &str = "agents";
pub const KEYWORD_MATCH: &str = "match";
pub const KEYWORD_WHERE: &str = "where";
pub const KEYWORD_ON: &str = "on";
pub const KEYWORD_PASS: &str = "pass";
pub const KEYWORD_FAIL: &str = "fail";

pub const SOURCE_OP_EQ: &str = "==";
pub const SOURCE_OP_NEQ: &str = "!=";
pub const SOURCE_OP_GT: &str = ">";
pub const SOURCE_OP_GTE: &str = ">=";
pub const SOURCE_OP_LT: &str = "<";
pub const SOURCE_OP_LTE: &str = "<=";
pub const SOURCE_OP_IN: &str = "in";
pub const SOURCE_OP_NOT_IN: &str = "not_in";
pub const SOURCE_OP_EXISTS: &str = "exists";
pub const SOURCE_OP_NOT_EXISTS: &str = "not_exists";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    Proposed,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceQuantifier {
    Exists,
    None,
    Forall,
    Count,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceEffect {
    Allow,
    Block,
    Warn,
    RequireHumanApproval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourcePredicateOp {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
    In,
    NotIn,
    Exists,
    NotExists,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn source_keywords_are_documented_spellings() {
        assert_eq!(KEYWORD_POLICY, "policy");
        assert_eq!(KEYWORD_TOOL, "tool");
        assert_eq!(KEYWORD_ARGS, "args");
        assert_eq!(KEYWORD_RESULT, "result");
        assert_eq!(KEYWORD_ENV, "env");
        assert_eq!(KEYWORD_RUNTIME, "runtime");
        assert_eq!(KEYWORD_DESCRIPTION, "description");
        assert_eq!(KEYWORD_WHEN, "when");
        assert_eq!(KEYWORD_REQUIRE, "require");
        assert_eq!(KEYWORD_AGENTS, "agents");
        assert_eq!(KEYWORD_MATCH, "match");
        assert_eq!(KEYWORD_WHERE, "where");
        assert_eq!(KEYWORD_ON, "on");
        assert_eq!(KEYWORD_PASS, "pass");
        assert_eq!(KEYWORD_FAIL, "fail");
    }

    #[test]
    fn source_operators_are_documented_spellings() {
        assert_eq!(SOURCE_OP_EQ, "==");
        assert_eq!(SOURCE_OP_NEQ, "!=");
        assert_eq!(SOURCE_OP_GT, ">");
        assert_eq!(SOURCE_OP_GTE, ">=");
        assert_eq!(SOURCE_OP_LT, "<");
        assert_eq!(SOURCE_OP_LTE, "<=");
        assert_eq!(SOURCE_OP_IN, "in");
        assert_eq!(SOURCE_OP_NOT_IN, "not_in");
        assert_eq!(SOURCE_OP_EXISTS, "exists");
        assert_eq!(SOURCE_OP_NOT_EXISTS, "not_exists");
    }

    #[test]
    fn source_enums_serialize_as_language_words() {
        assert_eq!(json!(SourceStatus::Proposed), json!("proposed"));
        assert_eq!(json!(SourceQuantifier::Forall), json!("forall"));
        assert_eq!(
            json!(SourceEffect::RequireHumanApproval),
            json!("require_human_approval")
        );
        assert_eq!(json!(SourcePredicateOp::NotIn), json!("not_in"));
    }
}
