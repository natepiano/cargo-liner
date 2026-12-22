//! Check local edits against the original binding scope.

use std::collections::BTreeMap;
use std::error::Error;

use super::ComparedSource;
use super::ComparisonSource;
use super::edits;
use super::edits::EditProof;
use crate::binding::alignment;
use crate::binding::alignment::AlignmentProof;
use crate::binding::pairs::RenamePairs;
use crate::binding::patterns::PatternKind;
use crate::binding::scan;
use crate::binding::scan::BindingScan;
use crate::rename_admission::BindingRename;
use crate::rename_admission::OwnedRename;

type TestResult<T> = Result<T, Box<dyn Error>>;

fn local(source: &str) -> TestResult<BindingRename<'_>> {
    Ok(BindingRename {
        line: 2,
        text: source.lines().nth(1).ok_or("missing binding")?,
        old:  "old",
        new:  "fresh",
    })
}

pub(super) fn check(
    source: &str,
    edited: &str,
    kind: PatternKind,
    explained: bool,
) -> TestResult<()> {
    let rename = local(source)?;
    let renames = std::slice::from_ref(&rename);
    let pairs = RenamePairs::from(renames);
    let before = BindingScan::read(source.to_owned())?;
    let after = BindingScan::read(edited.to_owned())?;
    let scope = before
        .locate(&rename)
        .map_err(|_| format!("missing scope in {source}"))?;
    assert!(scope.kind == kind, "{source}");
    let AlignmentProof::Proved(map) = alignment::binding_alignment(&before, &after, &pairs) else {
        return Err(format!("unaligned {source}").into());
    };
    let in_scope = map
        .edits
        .iter()
        .all(|edit| scan::contains(&scope.ranges, edit.before));
    let results = edits::compare(
        &ComparedSource::Present(Ok(Box::new(before))),
        &ComparedSource::Present(Ok(Box::new(after))),
        renames,
        &pairs,
    );
    let applied = matches!(
        results.checks.get(&OwnedRename::from(&rename)),
        Some(Ok(EditProof::Applied(_)))
    );
    assert_eq!(applied && in_scope, explained, "{source} => {edited}");
    Ok(())
}

#[test]
fn reflow_maps_the_first_token_of_each_line() -> TestResult<()> {
    let source = "fn f() {\n    let old = 1;\n    consume(old);\n}\n";
    let edited = "fn f() {\n\n    let fresh =\n        1;\n    consume(fresh);\n}\n";
    check(source, edited, PatternKind::Let, true)?;
    let before = BindingScan::read(source.to_owned())?;
    let after = BindingScan::read(edited.to_owned())?;
    let rename = local(source)?;
    let renames = std::slice::from_ref(&rename);
    let pairs = RenamePairs::from(renames);
    let AlignmentProof::Proved(map) = alignment::binding_alignment(&before, &after, &pairs) else {
        return Err("missing alignment".into());
    };
    let mut lines = BTreeMap::new();
    for (token, index) in before.tokens.iter().zip(map.locations) {
        let target = index.ok_or("missing token")?;
        lines.entry(token.line).or_insert(after.tokens[target].line);
    }
    let proof = edits::compare(
        &ComparedSource::Present(Ok(Box::new(before))),
        &ComparedSource::Present(Ok(Box::new(after))),
        renames,
        &pairs,
    );
    assert!(proof.explained);
    assert_eq!(proof.line_map, lines);
    assert_eq!(lines, BTreeMap::from([(1, 1), (2, 3), (3, 5), (4, 6)]));
    Ok(())
}

#[test]
fn local_edits_respect_pattern_boundaries() -> TestResult<()> {
    for (kind, line, tail) in [
        (
            PatternKind::ConditionLet,
            "if let Some(old) = old && old.ready() {\n        consume(old);\n    }",
            " else { consume(old); }",
        ),
        (
            PatternKind::ConditionLet,
            "while let Some(old) = old && old.ready() {\n        consume(old);\n    }",
            "\n    consume(old);",
        ),
        (
            PatternKind::ConditionLet,
            "if ready && let Some(old) = input { consume(old); }",
            "",
        ),
        (
            PatternKind::For,
            "for (old, other) in old { consume(old); }",
            "\n    consume(old);",
        ),
        (
            PatternKind::Closure,
            "let callback = |old| consume(old);",
            "\n    consume(old);",
        ),
        (
            PatternKind::Closure,
            "let callback = move |old: T| { consume(old); };",
            "\n    consume(old);",
        ),
        (
            PatternKind::Closure,
            "let callback = |old| -> T { old };",
            "\n    consume(old);",
        ),
        (PatternKind::Closure, "consume(|old| old)", " + old;"),
    ] {
        let source = format!("fn f() {{\n    {line}{tail}\n}}\n");
        let changed = line
            .replace("old", "fresh")
            .replace("= fresh &&", "= old &&")
            .replace("in fresh {", "in old {");
        check(&source, &source.replace(line, &changed), kind, true)?;
    }
    let source = "fn f() {\n    consume(|old| old) + old;\n}\n";
    check(
        source,
        &source.replace("old", "fresh"),
        PatternKind::Closure,
        false,
    )
}

#[test]
fn guards_and_parameters_bind_only_their_own_names() -> TestResult<()> {
    for arm in [
        "Some(old) if old.ready() => { consume(old); }",
        "Some(old) => consume(old),",
    ] {
        let source =
            format!("fn f() {{ match input {{\n    {arm}\n    None => consume(old),\n}} }}\n");
        check(
            &source,
            &source.replace(arm, &arm.replace("old", "fresh")),
            PatternKind::MatchArm,
            true,
        )?;
    }
    for parameter in ["old: &T", "Foo { label: old }: Foo", "(old, other): (T, T)"] {
        let source = format!(
            "impl X {{\n    fn f<T>(&self, {parameter}, next: Map<A, B>) {{ consume(old); }}\n}}\n"
        );
        check(
            &source,
            &source.replace("old", "fresh"),
            PatternKind::FunctionParameter,
            true,
        )?;
    }
    let source = "/// Keep the old value.\nfn f(old: T) { inspect(record.old); consume(Record { old: old }); }\n";
    let edited = source
        .replace("f(old:", "f(fresh:")
        .replace("old: old", "old: fresh");
    check(source, &edited, PatternKind::FunctionParameter, true)?;
    let field = "struct Foo {\n    old: T,\n}\n";
    assert!(
        BindingScan::read(field.to_owned())?
            .locate(&local(field)?)
            .is_err()
    );
    Ok(())
}

#[test]
fn shorthand_expands_without_changing_the_field() -> TestResult<()> {
    for body in [
        "let old = input;\n    consume(Foo { old });",
        "let Foo { old } = input;\n    consume(old);",
    ] {
        let source = format!("fn f() {{\n    {body}\n}}\n");
        let edited = source
            .replace("old", "fresh")
            .replace("Foo { fresh }", "Foo { old: fresh }");
        check(&source, &edited, PatternKind::Let, true)?;
    }
    let source = "/// An old event.\npub(super) fn now(old: Event) -> Self { Self { old } }\n";
    let missed = source.replace("now(old:", "now(fresh:");
    let edited = missed.replace("Self { old }", "Self { old: fresh }");
    check(source, &missed, PatternKind::FunctionParameter, false)?;
    check(source, &edited, PatternKind::FunctionParameter, true)?;
    Ok(())
}

#[test]
fn file_names_prevent_ambiguous_local_edits() -> TestResult<()> {
    for source in [
        "fn f() {\n    let old = input;\n    consume(Foo { fresh: old });\n}\n",
        "fn f() {\n    let Foo { fresh: old } = input;\n    consume(old);\n}\n",
        "fn f() { let fresh = 10;\n let old = 1;\n { let old = 2; consume(fresh); }\n consume(old); }\n",
        "const fresh: i32 = 2; fn f() {\n let old = 1;\n consume(old); }\n",
        "use provider::fresh; fn f() {\n let old = 1;\n consume(old); }\n",
        "use provider::*; fn f() {\n let old = 1;\n consume(old); }\n",
    ] {
        let rename = local(source)?;
        let scan = BindingScan::read(source.to_owned())?;
        assert!(scan.check_file_names(&rename).is_err(), "{source}");
        let edited = source
            .replace("let old", "let fresh")
            .replace("fresh: old", "fresh")
            .replace("consume(old)", "consume(fresh)");
        let renames = std::slice::from_ref(&rename);
        let results = edits::compare(
            &ComparedSource::from(ComparisonSource::Text(source.to_owned())),
            &ComparedSource::from(ComparisonSource::Text(edited)),
            renames,
            &RenamePairs::from(renames),
        );
        assert!(
            matches!(
                results.checks.get(&OwnedRename::from(&rename)),
                Some(Err(_))
            ),
            "{source}"
        );
    }
    let source = "fn f() {\n let old = 1;\n consume(old); }\nfn fresh_count() {}\n";
    check(
        source,
        &source.replace("old", "fresh"),
        PatternKind::Let,
        true,
    )
}
