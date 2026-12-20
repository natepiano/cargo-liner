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
