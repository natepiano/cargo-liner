//! A function pointer type keeps the owner of the enclosing source line.

use super::SourceSites;
use super::TestResult;
use super::Utf8Source;

const WORK: &[&[&str]] = &[&["fn work"]];

fn assert_owner(source: &str, line: usize, expected: &[&[&str]]) -> TestResult<()> {
    let old = SourceSites::read(&Utf8Source::new(source.to_owned()))?;
    let new = SourceSites::read(&Utf8Source::new(format!("// heading\n{source}")))?;
    old.check_owner(line)?;
    let chain = old
        .enclosing(line)
        .map(|item| item.identity.as_slice())
        .collect::<Vec<_>>();
    assert_eq!(chain, expected, "{source}");
    assert!(old.same_owner(line, &new, line + 1)?, "{source}");
    Ok(())
}

#[test]
fn function_pointer_let_keeps_owner() -> TestResult<()> {
    let source = "fn work() {\n    let callback: unsafe extern \"C\" fn() = target;\n}\n";
    assert_owner(source, 2, WORK)
}

#[test]
fn function_pointer_parameter_keeps_owner() -> TestResult<()> {
    assert_owner("fn work(cb: extern \"C\" fn(u8) -> u8) {}\n", 1, WORK)
}

#[test]
fn function_pointer_field_keeps_both_owners() -> TestResult<()> {
    let source = "fn work() {\n    struct Callbacks {\n        cb: unsafe fn(),\n    }\n}\n";
    let owners: &[&[&str]] = &[&["fn work"], &["fn work", "struct Callbacks"]];
    assert_owner(source, 3, owners)
}

#[test]
fn function_pointer_return_keeps_owner() -> TestResult<()> {
    let source = "fn work() -> unsafe extern \"system\" fn() { target }\n";
    assert_owner(source, 1, WORK)
}

#[test]
fn function_pointer_type_contexts_keep_owner() -> TestResult<()> {
    for declaration in [
        r#"let callback: Option<unsafe extern "C" fn()> = None;"#,
        r#"let callback = target as unsafe extern "C" fn();"#,
        r#"let callback: &dyn Fn(unsafe extern "C" fn()) = target;"#,
        r#"let callback: extern fn() -> unsafe extern "C" fn() = target;"#,
    ] {
        let source = format!("fn work() {{\n    {declaration}\n}}\n");
        assert_owner(&source, 2, WORK)?;
    }
    Ok(())
}

#[test]
fn function_pointer_impl_bound_keeps_owner() -> TestResult<()> {
    let parameter = "fn work(cb: impl Fn(unsafe extern \"C\" fn())) {}\n";
    let result = "fn work() -> impl Fn(unsafe extern \"C\" fn()) { target }\n";
    assert_owner(parameter, 1, WORK)?;
    assert_owner(result, 1, WORK)
}
