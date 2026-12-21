//! Compiler error messages: suggestions, hints, recovery and rendering.
use sensys_engine::{render_diagnostics, Compiled, Diagnostic, LoweringContext};

fn compile(
    source: &str,
    ctx: LoweringContext,
) -> Result<Compiled, Vec<Diagnostic>> {
    Compiled::from_source_diagnostics(source, ctx)
}

const DECLS: &str = "SENSYS 1
TOOL send_refund { ARGS { case_id: string amount: number note: string? } RESULT { refund_id: string } }
TOOL lookup { ARGS { q: string } }
ENV { limit: number = 1000 }
";

fn ctx() -> LoweringContext {
    LoweringContext {
        policy_bundle_id: "t".into(),
        version: "0.1.0".into(),
        environment_id: "default".into(),
    }
}

fn errors(body: &str) -> Vec<Diagnostic> {
    match compile(&format!("{DECLS}{body}\n"), ctx()) {
        Ok(_) => panic!("expected errors for:\n{body}"),
        Err(d) => d,
    }
}

/// The only error's message and help lines.
fn error(body: &str) -> (String, Vec<String>) {
    let d = errors(body);
    assert_eq!(d.len(), 1, "{d:#?}");
    (d[0].message.clone(), d[0].hints.help.clone())
}

fn policy(require: &str) -> String {
    format!("POLICY p {{ WHEN send_refund.PROPOSED {require} ON PASS ALLOW ON FAIL BLOCK }}")
}

#[track_caller]
fn expect(body: &str, message: &str, help: &str) {
    let (m, h) = error(body);
    assert_eq!(m, message);
    assert_eq!(h, [help], "for message {m:?}");
}

#[test]
fn misspelled_names_get_suggestions() {
    expect(
        &policy("REQUIRE event.args.ammount > 5"),
        "unknown field `ammount` in `event.args`",
        "did you mean `amount`?",
    );
    expect(
        &policy("REQUIRE event.args.amount < env.limt"),
        "unknown field `limt` in `env`",
        "did you mean `limit`?",
    );
    expect(
        "POLICY p { WHEN send_refnd.PROPOSED REQUIRE event.args.amount > 5 ON PASS ALLOW ON FAIL BLOCK }",
        "unknown trigger tool `send_refnd`",
        "did you mean `send_refund`?",
    );
    expect(
        &policy("LET prior = SELECT COUNT() FROM lookup.COMPLETED AS l REQUIRE prior_ > 0"),
        "unknown name `prior_`",
        "did you mean `prior`?",
    );
    expect(
        &policy("LET n = SELECT COUNT() FROM lookp.COMPLETED AS l REQUIRE n > 0"),
        "unknown tool `lookp`",
        "did you mean `lookup`?",
    );
    expect(
        &policy("LET r = SELECT LATEST s FROM send_refund.COMPLETED AS s REQUIRE r.result.refund EXISTS"),
        "unknown field `refund` in `r.result`",
        "did you mean `refund_id`?",
    );
}

#[test]
fn misspelled_keywords_get_suggestions() {
    expect(
        "POLICY p { WHEN send_refund.PROPOSED REQUIRE event.args.amount > 5 ON PASS ALLOW ON FIAL BLOCK }",
        "expected PASS, FAIL, MISSING, or ERROR",
        "did you mean `FAIL`?",
    );
    expect(
        "POLICY p { WHEN send_refund.PROPOSED REQUIRE event.args.amount > 5 ON PASS ALOW ON FAIL BLOCK }",
        "expected ALLOW, WARN, REQUIRE_HUMAN_APPROVAL, or BLOCK",
        "did you mean `ALLOW`?",
    );
    expect(
        "TOOL x { ARGS { a: strng } }",
        "unknown type `strng`",
        "did you mean `string`?",
    );
    expect(
        "POLICY p { WHEN send_refund.PROPOSD REQUIRE event.args.amount > 5 ON PASS ALLOW ON FAIL BLOCK }",
        "expected `PROPOSED`, found `PROPOSD`",
        "did you mean `PROPOSED`?",
    );
    expect(
        &policy("LET n = SELECT COUNT() FROM lookup.COMPLTED AS l REQUIRE n > 0"),
        "expected COMPLETED or FAILED",
        "did you mean `COMPLETED`?",
    );
    expect(
        "POLICY p { when send_refund.PROPOSED REQUIRE event.args.amount > 5 ON PASS ALLOW ON FAIL BLOCK }",
        "expected `WHEN`; keywords are uppercase",
        "write `WHEN`",
    );
    expect(
        &policy("REQUIRE event.args.amount > 5 REQUIR event.args.amount < 9"),
        "expected LET, REQUIRE, ON, or `}`, found `REQUIR`",
        "did you mean `REQUIRE`?",
    );
    expect(
        "policy p { }",
        "expected TOOL, ENV, AGENTS, RUNTIME, or POLICY, found `policy`",
        "did you mean `POLICY`?",
    );
}

#[test]
fn habits_from_other_languages_get_hints() {
    expect(
        &policy("REQUIRE event.args.amount = 5"),
        "expected LET, REQUIRE, ON, or `}`, found `=`",
        "use `==` to compare values",
    );
    expect(
        &policy("REQUIRE event.args.amount > 5 && event.args.amount < 9"),
        "invalid character `&`",
        "SenSys uses `AND` for logical and",
    );
    expect(
        &policy("REQUIRE event.args.amount > 5 || event.args.amount < 9"),
        "invalid character `|`",
        "SenSys uses `OR` for logical or",
    );
    expect(
        &policy("REQUIRE !(event.args.amount > 5)"),
        "expected `!=`",
        "SenSys uses `NOT` for negation and `!=` for inequality",
    );
}

#[test]
fn scoping_mistakes_are_explained() {
    expect(
        &policy("LET n = SELECT COUNT() FROM lookup.COMPLETED AS l REQUIRE l.args.q == \"x\""),
        "unknown name `l`",
        "`l` is an alias of the query for `n`; it is only visible inside that query",
    );
    expect(
        &policy("LET a = SELECT ALL x FROM b AS x LET b = SELECT ALL l FROM lookup.COMPLETED AS l REQUIRE a EXISTS"),
        "unknown or forward binding `b`",
        "`b` is declared later; move its LET above this one",
    );
}

#[test]
fn unclosed_policy_points_at_its_opening_brace() {
    let source = format!(
        "{DECLS}POLICY p {{ WHEN send_refund.PROPOSED REQUIRE event.args.amount > 5 ON PASS ALLOW ON FAIL BLOCK\n\
         POLICY q {{ WHEN lookup.PROPOSED REQUIRE event.args.q == \"x\" ON PASS ALLOW ON FAIL BLOCK }}\n"
    );
    let d = compile(&source, ctx()).unwrap_err();
    assert_eq!(d.len(), 1, "{d:#?}");
    assert_eq!(d[0].message, "unclosed `{` of POLICY `p`, found `POLICY`");
    assert_eq!(d[0].span.line, 6);
    let (note, at) = &d[0].hints.notes[0];
    assert_eq!(note, "the policy's `{` opened here");
    assert_eq!((at.line, at.column), (5, 10));
}

#[test]
fn reports_an_error_per_broken_declaration() {
    // Semantic errors: the first of each policy.
    let d = errors(&format!(
        "{}\n{}\nPOLICY r {{ WHEN lookup.PROPOSED REQUIRE event.args.qq == \"x\" ON PASS ALLOW ON FAIL BLOCK }}",
        policy("REQUIRE event.args.ammount > 5"),
        policy("REQUIRE event.args.amount > 5").replace("POLICY p", "POLICY q")
    ));
    let messages: Vec<&str> = d.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        messages,
        [
            "unknown field `ammount` in `event.args`",
            "unknown field `qq` in `event.args`"
        ]
    );
    // Parse errors: recovery at the next declaration, no cascade.
    let d = errors(
        "POLICY p { WHEN send_refund.PROPOSED REQUIRE event.args.amount > 5 ON PASS ALOW ON FAIL BLOCK }
TOOL x { ARGS { a: strng } }
POLICY q { WHEN lookup.PROPOSED REQUIRE event.args.q == \"x\" ON PASS ALLOW ON FIAL BLOCK }",
    );
    let lines: Vec<usize> = d.iter().map(|d| d.span.line).collect();
    assert_eq!(lines, [5, 6, 7], "{d:#?}");
    // Duplicates are all reported.
    let d = errors("TOOL lookup { ARGS { q: string } }\nTOOL send_refund { }");
    assert_eq!(d.len(), 2, "{d:#?}");
    // At most 20.
    let many: String = (0..30)
        .map(|i| format!("TOOL t{i} {{ ARGS {{ a: strng }} }}\n"))
        .collect();
    assert_eq!(errors(&many).len(), 20);
}

#[test]
fn renders_like_rustc() {
    let source = format!("{DECLS}{}\n", policy("REQUIRE event.args.ammount > 5"));
    let d = compile(&source, ctx()).unwrap_err();
    assert_eq!(
        render_diagnostics(&d, &source, "refunds.sensys"),
        "error: unknown field `ammount` in `event.args`
 --> refunds.sensys:5:46
  |
5 | POLICY p { WHEN send_refund.PROPOSED REQUIRE event.args.ammount > 5 ON PASS ALLOW ON FAIL BLOCK }
  |                                              ^^^^^^^^^^^^^^^^^^
  = help: did you mean `amount`?

error: could not compile `refunds.sensys` (1 error)
"
    );
}

#[test]
fn valid_programs_still_compile() {
    let source = format!("{DECLS}{}\n", policy("REQUIRE event.args.amount > 5"));
    assert!(compile(&source, ctx()).is_ok());
}
