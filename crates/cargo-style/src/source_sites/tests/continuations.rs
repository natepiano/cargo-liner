//! Exercise the same expressions in the parser and the original-site command.

use super::TestResult;
use super::assert_continuation;

#[test]
fn enum_variant_brace_comma_continues() -> TestResult<()> {
    assert_continuation("enum Answer { Scope { edge_id: EdgeId }, Sequence { blocker: Id }, }")
}

#[test]
fn match_arm_brace_comma_continues() -> TestResult<()> {
    assert_continuation("match outcome { Ok(x) => { consume(x); }, Err(e) => report(e), };")
}

#[test]
fn destructuring_brace_arrow_continues() -> TestResult<()> {
    assert_continuation(
        "match request { Request::Run { coordination_run_id } => Some(coordination_run_id), _ => None };",
    )
}

#[test]
fn destructuring_brace_equals_continues() -> TestResult<()> {
    assert_continuation("let ExportRequest { name, path } = request;")
}

#[test]
fn destructuring_let_else_continues() -> TestResult<()> {
    assert_continuation("let UseBinding::Named { name, path } = binding else { return; };")
}

#[test]
fn block_expression_else_continues() -> TestResult<()> {
    assert_continuation("let Some(value) = { next() } else { return; };")
}

#[test]
fn unsafe_block_postfix_question_continues() -> TestResult<()> {
    assert_continuation("let bytes = unsafe { pixels.as_slice() }?;")
}

#[test]
fn block_postfix_dot_continues() -> TestResult<()> {
    assert_continuation("let bytes = unsafe { pixels.as_slice() }.len();")
}

#[test]
fn attribute_before_let() -> TestResult<()> {
    assert_continuation("#[cfg(test)] let value = next();")
}

#[test]
fn attribute_before_if() -> TestResult<()> {
    assert_continuation(
        r#"#[allow(clippy::cast_precision_loss, reason = "display-only")] if value > 1 { draw(); }"#,
    )
}

#[test]
fn attribute_before_block() -> TestResult<()> { assert_continuation("#[cfg(test)] { draw(); }") }

#[test]
fn attribute_before_call() -> TestResult<()> { assert_continuation("#[cfg(test)] draw();") }

#[test]
fn attribute_before_field() -> TestResult<()> {
    assert_continuation("let pair = Pair { #[cfg(test)] a: 1, b: 2 };")
}

#[test]
fn qualified_self_path_starts_expression() -> TestResult<()> {
    assert_continuation("<Self as crate::Action>::ALL;")
}

#[test]
fn qualified_reference_path_starts_expression() -> TestResult<()> {
    assert_continuation("<&str>::try_from(properties.get(key)?);")
}

#[test]
fn binding_at_struct_pattern_continues() -> TestResult<()> {
    assert_continuation(
        "match resolution { resolved @ ImportResolution::Resolved { .. } => consume(resolved), _ => () };",
    )
}

#[test]
fn struct_fields_have_field_boundaries() -> TestResult<()> {
    assert_continuation("struct CachedRepoData { pub repo: Repo, pub(crate) data: Data, }")
}

#[test]
fn shorthand_fields_have_field_boundaries() -> TestResult<()> {
    assert_continuation("let data = CachedRepoData { repo: owner_repo.clone(), data, ..previous };")
}

#[test]
fn variant_fields_and_shorthand_patterns_have_field_boundaries() -> TestResult<()> {
    assert_continuation(
        "match value { Event::Ready { repo, data } => { consume(data); }, Event::Waiting => wait(), };",
    )
}

#[test]
fn generic_and_closure_commas_do_not_start_statements() -> TestResult<()> {
    assert_continuation(
        "let f = |a: A, mut b: B| { consume(a, &mut b); }; let x = Map::<A, dyn Trait>::new();",
    )
}
