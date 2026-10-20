mod common;

use common::{ctx, simple_valid_ast_strategy, simple_valid_source};
use sensys_engine::{
    compile_sensys_source, lower_sensys_file_ast, parse_sensys, validate_sensys_file_ast, PredicateOp,
    Quantifier, ToolCallStatus,
};
use proptest::prelude::*;
use std::panic;

proptest! {
    #[test]
    fn generated_valid_sources_compile(suffix in "[a-z][a-z0-9_]{0,8}", description in "[a-zA-Z0-9 _.,-]{0,40}") {
        let source = simple_valid_source(&suffix, &description);
        let compiled = compile_sensys_source(&source, ctx()).unwrap();

        prop_assert_eq!(compiled.policy_bundle.policies.len(), 1);
        prop_assert_eq!(&compiled.policy_bundle.policies[0].policy_id, &format!("policy_{suffix}"));
        prop_assert_eq!(&compiled.policy_bundle.policies[0].description, &description);
    }

    #[test]
    fn generated_unknown_match_tools_fail_semantic_validation(suffix in "[a-z][a-z0-9_]{0,8}") {
        let source = simple_valid_source(&suffix, "semantic failure")
            .replace(&format!("match verify_{suffix} completed"), "match missing_tool completed");

        let err = compile_sensys_source(&source, ctx()).unwrap_err();

        prop_assert!(err.to_string().contains("unknown tool `missing_tool`"));
    }

    #[test]
    fn arbitrary_source_never_panics(input in "\\PC{0,256}") {
        let parse_result = panic::catch_unwind(|| parse_sensys(&input));
        prop_assert!(parse_result.is_ok());

        let compile_result = panic::catch_unwind(|| compile_sensys_source(&input, ctx()));
        prop_assert!(compile_result.is_ok());
    }

    #[test]
    fn valid_ast_lowers_without_changing_core_policy_fields(ast in simple_valid_ast_strategy()) {
        validate_sensys_file_ast(&ast).unwrap();

        let policy_ast = &ast.policies[0];
        let requirement_ast = &policy_ast.requirements[0];
        let predicate_ast = &requirement_ast.where_clauses[0];
        let expected_policy_id = policy_ast.id.clone();
        let expected_trigger_tool = policy_ast.when.tool.clone();
        let expected_requirement_id = requirement_ast.id.clone().unwrap();
        let expected_pattern_tool = requirement_ast.match_.tool.clone();
        let expected_on_pass = policy_ast.effects.on_pass;
        let expected_on_fail = policy_ast.effects.on_fail;
        let expected_predicate_op = predicate_ast.op;

        let compiled = lower_sensys_file_ast(ast, ctx()).unwrap();
        let policy = &compiled.policy_bundle.policies[0];
        let requirement = &policy.requirements[0];
        let predicate = &requirement.where_[0];

        prop_assert_eq!(&policy.policy_id, &expected_policy_id);
        prop_assert_eq!(&policy.trigger.tool, &expected_trigger_tool);
        prop_assert_eq!(policy.trigger.status, sensys_engine::TriggerStatus::Proposed);
        prop_assert_eq!(&requirement.requirement_id, &expected_requirement_id);
        prop_assert_eq!(requirement.quantifier, Quantifier::Exists);
        prop_assert_eq!(&requirement.pattern.tool, &expected_pattern_tool);
        prop_assert_eq!(requirement.pattern.status, ToolCallStatus::Completed);
        prop_assert_eq!(predicate.op, PredicateOp::Eq);
        prop_assert_eq!(lowered_predicate_name(expected_predicate_op), "eq");
        prop_assert_eq!(policy.effect.on_pass, sensys_engine::EffectAction::Allow);
        prop_assert_eq!(policy.effect.on_fail, sensys_engine::EffectAction::Block);
        prop_assert_eq!(lowered_effect_name(expected_on_pass), "allow");
        prop_assert_eq!(lowered_effect_name(expected_on_fail), "block");
    }

    #[test]
    fn valid_ast_compiled_bundle_references_declared_tools_only(ast in simple_valid_ast_strategy()) {
        validate_sensys_file_ast(&ast).unwrap();
        let compiled = lower_sensys_file_ast(ast, ctx()).unwrap();
        let declared = compiled
            .tool_registry
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();

        for policy in &compiled.policy_bundle.policies {
            prop_assert!(declared.contains(policy.trigger.tool.as_str()));
            for requirement in &policy.requirements {
                prop_assert!(declared.contains(requirement.pattern.tool.as_str()));
            }
        }
    }
}

fn lowered_predicate_name(op: sensys_engine::SourcePredicateOp) -> &'static str {
    match op {
        sensys_engine::SourcePredicateOp::Eq => "eq",
        sensys_engine::SourcePredicateOp::Neq => "neq",
        sensys_engine::SourcePredicateOp::Gt => "gt",
        sensys_engine::SourcePredicateOp::Gte => "gte",
        sensys_engine::SourcePredicateOp::Lt => "lt",
        sensys_engine::SourcePredicateOp::Lte => "lte",
        sensys_engine::SourcePredicateOp::In => "in",
        sensys_engine::SourcePredicateOp::NotIn => "not_in",
        sensys_engine::SourcePredicateOp::Exists => "exists",
        sensys_engine::SourcePredicateOp::NotExists => "not_exists",
    }
}

fn lowered_effect_name(effect: sensys_engine::SourceEffect) -> &'static str {
    match effect {
        sensys_engine::SourceEffect::Allow => "allow",
        sensys_engine::SourceEffect::Block => "block",
        sensys_engine::SourceEffect::Warn => "warn",
        sensys_engine::SourceEffect::RequireHumanApproval => "require_human_approval",
    }
}
