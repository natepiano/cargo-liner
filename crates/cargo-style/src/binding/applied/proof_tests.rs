//! Compare local edits with the recorded declaration.

use std::error::Error;

use super::ComparedSource;
use super::ComparisonSource;
use super::edits;
use super::edits::EditProof;
use super::local_tests;
use crate::binding::Declaration;
use crate::binding::NameChangePolicy;
use crate::binding::SingleNameChange;
use crate::binding::alignment;
use crate::binding::alignment::AlignmentProof;
use crate::binding::comment_plan;
use crate::binding::comment_plan::CommentPlan;
use crate::binding::pairs::RenamePairs;
use crate::binding::patterns::PatternKind;
use crate::binding::scan::BindingScan;
use crate::binding::scope_tests;
use crate::rename_admission::BindingRename;
use crate::rename_admission::OwnedRename;

type TestResult<T> = Result<T, Box<dyn Error>>;

fn compare(source: &str, edited: &str, line: usize, expected: &str) -> TestResult<()> {
    compare_name(source, edited, line, "old", expected)
}

fn compare_name(
    source: &str,
    edited: &str,
    line: usize,
    old: &str,
    expected: &str,
) -> TestResult<()> {
    let text = source.lines().nth(line - 1).ok_or("missing source line")?;
    let rename = BindingRename {
        line,
        text,
        old,
        new: "fresh",
    };
    let renames = std::slice::from_ref(&rename);
    let results = edits::compare(
        &ComparedSource::from(ComparisonSource::Text(source.to_owned())),
        &ComparedSource::from(ComparisonSource::Text(edited.to_owned())),
        renames,
        &RenamePairs::from(renames),
    );
    let actual = match results
        .checks
        .get(&OwnedRename::from(&rename))
        .ok_or("missing proof")?
    {
        Ok(EditProof::Applied(_)) => "applied",
        Ok(EditProof::Unchanged) => "unchanged",
        Ok(EditProof::InlineModule { .. }) => "module",
        Err(_) => "refused",
    };
    assert_eq!(actual, expected, "{source} => {edited}");
    Ok(())
}

#[test]
fn ambiguous_locations_have_no_scope() -> TestResult<()> {
    for (source, line, text) in [
        (
            "fn f() {\n    let old = input;\n} fn g() {\n    let old = input;\n}\n",
            3,
            "let old = input;",
        ),
        (
            "fn f() {\n    let (old, old) = input;\n}\n",
            2,
            "    let (old, old) = input;",
        ),
    ] {
        let rename = BindingRename {
            line,
            text,
            old: "old",
            new: "fresh",
        };
        let scan = BindingScan::read(source.to_owned())?;
        assert!(scan.locate(&rename).is_err());
        let renames = std::slice::from_ref(&rename);
        let results = edits::compare(
            &ComparedSource::Present(Ok(Box::new(scan))),
            &ComparedSource::from(ComparisonSource::Text(source.replace("old", "fresh"))),
            renames,
            &RenamePairs::from(renames),
        );
        assert!(matches!(
            results.checks.get(&OwnedRename::from(&rename)),
            Some(Err(_))
        ));
    }
    Ok(())
}
#[test]
fn items_and_types_prevent_a_local_proof() -> TestResult<()> {
    for (header, body) in [
        (
            "type old = u8; type wide = u16;",
            "let value: old = 0; consume(old);",
        ),
        ("struct Record { field: old }", "consume(old);"),
        ("struct old;", "consume(old);"),
        ("fn old() {}", "consume(old);"),
        ("use provider::old;", "consume(old);"),
        ("use provider::{old as another};", "consume(old);"),
        ("enum Kind { Item(old) }", "consume(old);"),
        ("#[derive(old)] struct Kind;", "consume(old);"),
        ("fn outer<old>() {}", "consume(old);"),
        ("", "let value: external::old = input; consume(old);"),
        ("", "let value = input as old; consume(old);"),
    ] {
        let source = format!("{header} fn f() {{\n let old = 1;\n {body}\n}}\n");
        let edited = source
            .replace("let old = 1", "let fresh = 1")
            .replace(body, &body.replace("old", "fresh"));
        compare(&source, &edited, 2, "refused")?;
    }
    Ok(())
}
#[test]
fn locals_in_other_functions_can_have_the_new_name() -> TestResult<()> {
    const TARGET: &str = "\nfn f() {\n let old = 1;\n consume(old);\n}\n";
    for (other, expected) in [
        ("fn g() { let fresh = 2; }", "applied"),
        ("fn g(fresh: usize) { consume(fresh); }", "applied"),
        (
            "fn g() { let fresh = 2; consume(fresh); } fn h() { let fresh = 3; }",
            "applied",
        ),
        ("fn fresh() {}", "refused"),
        ("static fresh: usize = 2;", "refused"),
        ("type fresh = usize;", "refused"),
        ("mod fresh {}", "refused"),
        ("use x::fresh;", "refused"),
        ("macro_rules! fresh { () => {} }", "refused"),
        ("macro_rules! m { () => { let fresh = 2; } }", "refused"),
        ("fn g() { let r#fresh = 2; }", "refused"),
        ("fn g() { consume(fresh); let fresh = 2; }", "refused"),
        ("fn g() { let fresh = 2; capture!(fresh); }", "refused"),
        ("fn g() { let fresh = 2; data.fresh(); }", "refused"),
        ("fn g() { let fresh = 2; let x: fresh = value; }", "refused"),
        (
            "fn g() { let fresh = 2; fn h() { use_it(fresh); } }",
            "refused",
        ),
        (
            "fn g() { let fresh = 2; } static fresh: usize = 1;",
            "refused",
        ),
        ("fn g() { let fresh = 2;", "refused"),
    ] {
        let source = format!("{other}{TARGET}");
        compare(&source, &source.replace("old", "fresh"), 3, expected)?;
    }
    let enclosing = "fn g() { let fresh = 2; fn f() {\n let old = 1;\n consume(old); } }\n";
    compare(enclosing, &enclosing.replace("old", "fresh"), 2, "refused")?;
    let source = format!("fn g() {{ let fresh = 2; let old = 3; }}{TARGET}");
    compare(
        &source,
        &source.replace("let old = 1", "let fresh = 1"),
        3,
        "refused",
    )
}
#[test]
fn iterator_blocks_hide_the_loop_body() -> TestResult<()> {
    for iterator in [
        "if true { [1] } else { [2] }",
        "match x { _ => [1] }",
        "{ [1] }",
        "Items { value: 1 }",
    ] {
        let source =
            format!("fn f() {{ let old = 99;\n for old in {iterator} {{ consume(old); }}\n}}\n");
        compare(
            &source,
            &source.replace("for old", "for fresh"),
            2,
            "refused",
        )?;
    }
    Ok(())
}
#[test]
fn format_macros_require_known_origins() -> TestResult<()> {
    for (header, call) in [
        (
            "macro_rules! println { ($text:literal) => { $text }; }",
            "println",
        ),
        ("fn r#macro_rules() {}", "println"),
        ("use provider::println;", "println"),
        ("use provider::{println};", "println"),
        ("", "provider::println"),
    ] {
        let source =
            format!("{header} fn f() {{\n let old = 1;\n let text = {call}!(\"{{old}}\");\n}}\n");
        compare(&source, &source.replace("old", "fresh"), 2, "refused")?;
    }
    Ok(())
}
#[test]
fn standard_names_do_not_prove_macro_origins() -> TestResult<()> {
    for header in [
        "macro_rules! vec { ($x:ident) => { stringify!($x) }; }",
        "#[r#macro_use] mod provider;",
        "macro vec($x:ident) { stringify!($x) }",
        "use provider::vec;",
        "use provider::{custom as vec};",
        "#[macro_use] extern crate provider;",
        "use provider::*;",
    ] {
        let source = format!("{header}\nfn f() {{\n let old = 1;\n (vec!(old), old)\n}}\n");
        compare(&source, &source.replace("old", "fresh"), 3, "refused")?;
    }
    Ok(())
}
#[test]
fn format_arguments_keep_escaped_braces() -> TestResult<()> {
    for expression in [
        concat!("println!(\"{{old}} {", "old:?}\")"),
        "format!(r#\"{old}\"#)",
        "write!(out, \"{old}\")",
        "writeln!(out, \"{old}\")",
        "assert!(ok, \"{old}\")",
        "debug_assert!(ok, \"{old}\")",
        "assert_eq!(a, b, \"{old}\")",
        "debug_assert_ne!(a, b, \"{old}\")",
    ] {
        let source = format!("fn f() {{\n    let old = input;\n    {expression};\n}}\n");
        let edited = source
            .replace("let old", "let fresh")
            .replace("{old:", "{fresh:")
            .replace("\"{old}", "\"{fresh}");
        compare(&source, &edited, 2, "applied")?;
    }
    Ok(())
}
#[test]
fn ordinary_strings_cannot_explain_an_edit() -> TestResult<()> {
    for expression in [
        "consume(\"{old}\")",
        "vec![\"{old}\"]",
        "write!(\"{old}\", \"text\")",
        "assert!(\"{old}\")",
        "assert_eq!(\"{old}\", b)",
        "format!(\"{}\", \"{old}\")",
    ] {
        let source = format!("fn f() {{\n    let old = input;\n    {expression};\n}}\n");
        compare(&source, &source.replace("old", "fresh"), 2, "refused")?;
    }
    Ok(())
}
#[test]
fn nested_bindings_keep_the_old_name() -> TestResult<()> {
    for inner in [
        "let callback = |old| consume(old);",
        "for old in input { consume(old); }",
        "match input { Some(old) => consume(old), _ => (), };",
        "fn inner(old: T) { consume(old); }",
    ] {
        let source =
            format!("fn f() {{\n    let old = input;\n    {inner}\n    consume(old);\n}}\n");
        let edited = source
            .replace("let old = input", "let fresh = input")
            .replace("\n    consume(old)", "\n    consume(fresh)");
        compare(&source, &edited, 2, "applied")?;
    }
    Ok(())
}
#[test]
fn unexplained_edits_prevent_a_binding_proof() -> TestResult<()> {
    for (tail, changed) in [
        (
            "Foo { old: value }; consume(old);",
            "Foo { fresh: value }; consume(fresh);",
        ),
        ("old.old();", "fresh.fresh();"),
        ("old + Module::old;", "fresh + Module::fresh;"),
        ("custom!(old);", "custom!(fresh);"),
        ("stringify!(old);", "stringify!(fresh);"),
        ("concat!(old);", "concat!(fresh);"),
        (
            "macro_rules! local { () => { old } }",
            "macro_rules! local { () => { fresh } }",
        ),
        (
            "let fresh = input; consume(old);",
            "let fresh = input; consume(fresh);",
        ),
        (
            "consume(old); consume(old);",
            "consume(fresh); consume(old);",
        ),
        ("Foo { old };", "Foo { fresh };"),
        (
            "println!(\"{fresh}\"); consume(old);",
            "println!(\"{fresh}\"); consume(fresh);",
        ),
    ] {
        let source = format!("fn f() {{\n    let old = input;\n    {tail}\n}}\n");
        let edited = source
            .replace("let old", "let fresh")
            .replace(tail, changed);
        compare(&source, &edited, 2, "refused")?;
    }
    Ok(())
}
#[test]
fn local_renames_require_known_macro_origins() -> TestResult<()> {
    let json = "use serde_json::json; fn other() { json!(1); }";
    for (case, header, call, admitted) in [
        ("json_outside_scope", json, "format", true),
        ("direct_import", "use x::format;", "format", false),
        ("alias", "use x::y as format;", "format", false),
        ("glob", "use x::*;", "format", false),
        (
            "macro_rules",
            "macro_rules! other { () => {} }",
            "format",
            false,
        ),
        ("json_in_scope", json, "json", false),
        ("std_alias", "use x as std;", "std::format", false),
        ("core_alias", "use x as core;", "core::assert_eq", false),
        (
            "std_path_import",
            "use std::time::Duration;",
            "std::format",
            true,
        ),
        (
            "extern_crate_alias",
            "extern crate provider as std;",
            "std::format",
            false,
        ),
        (
            "item_position_import",
            r#"use std::include as load; load!("imports.rs");"#,
            "format",
            false,
        ),
        ("provider_path", json, "provider::format", false),
        (
            "extern_crate_std",
            "extern crate std;",
            "std::format",
            false,
        ),
        ("local_module", "mod core;", "core::assert_eq", false),
        (
            "file_include",
            "use std::vec; fn other() { vec![1]; }\ninclude!(\"imports.rs\");",
            "format",
            false,
        ),
    ] {
        let source = format!("{header}\nfn f() {{\n let old = 1;\n {call}!(\"{{}}\", old);\n}}\n");
        let line = header.lines().count() + 2;
        let result = scope_tests::admission(&source, &source, "old", "fresh", line)?;
        let (status, proof) = if admitted {
            ("admitted", "applied")
        } else {
            ("unproved", "refused")
        };
        assert_eq!(result["status"], status, "{case}: {result}");
        compare(&source, &source.replace("old", "fresh"), line, proof)?;
    }
    let number_path =
        "fn f() {\n let old = 1;\n 0..provider::std::format!(\"{}\", old).len();\n}\n";
    let result = scope_tests::admission(number_path, number_path, "old", "fresh", 2)?;
    assert_eq!(result["status"], "unproved", "number_path: {result}");
    compare(
        number_path,
        &number_path.replace("old", "fresh"),
        2,
        "refused",
    )?;

    let nested_line =
        "fn f() {\n let old = 1;\n format!(\"{}\",\n provider::format!(\"{}\", old));\n}\n";
    let result = scope_tests::admission(nested_line, nested_line, "old", "fresh", 2)?;
    assert_eq!(result["status"], "unproved", "nested_line: {result}");
    assert_eq!(result["line"], 3, "nested_line: {result}");

    let nested_other_name =
        "fn f() {\n let old = 1;\n format!(\"{}\",\n provider::vec![old]);\n}\n";
    let result = scope_tests::admission(nested_other_name, nested_other_name, "old", "fresh", 2)?;
    assert_eq!(result["status"], "unproved", "nested_other_name: {result}");
    assert_eq!(result["line"], 3, "nested_other_name: {result}");

    let range_include = format!(
        "{json}\nfn f(include: i32) {{\n let old = 0..3;\n assert_eq!(old, 0..include);\n}}\n"
    );
    let result = scope_tests::admission(&range_include, &range_include, "old", "fresh", 3)?;
    assert_eq!(result["status"], "unproved", "range_include: {result}");
    Ok(())
}

#[test]
fn macro_visibility_depends_on_the_call() -> TestResult<()> {
    for (source, expected) in [
        (
            "use provider::vec; fn elsewhere() { vec![1]; }\nfn f() {\n let old = 1;\n (vec![1], old)\n}\n",
            "refused",
        ),
        (
            "use provider::Vec;\nfn f() {\n let old = 1;\n (vec![old], old)\n}\n",
            "applied",
        ),
        (
            "macro_rules! vec { ($x:ident) => { stringify!($x) }; }\nfn f() {\n let old = 1;\n old\n}\n",
            "applied",
        ),
    ] {
        compare(source, &source.replace("old", "fresh"), 3, expected)?;
    }
    let width = concat!(
        "fn f() {\n    let old = input;\n    println!(\"{",
        "old:old$}\");\n}\n"
    );
    compare(
        width,
        &width
            .replace("let old", "let fresh")
            .replace("{old:", "{fresh:"),
        2,
        "refused",
    )
}

#[test]
fn condition_patterns_require_an_unambiguous_body() -> TestResult<()> {
    for keyword in ["if", "while"] {
        for value in ["make::<{1+1}>()", "(make::<{1+1}>())", "({ make() })"] {
            let source = format!(
                "fn f() {{ let old = 99;\n {keyword} let Some(old) = {value} {{ return old; }}\n}}\n"
            );
            let rename = BindingRename {
                line: 2,
                text: source.lines().nth(1).ok_or("missing pattern")?,
                old:  "old",
                new:  "fresh",
            };
            assert!(BindingScan::read(source.clone())?.locate(&rename).is_err());
            let edited = source.replace("Some(old)", "Some(fresh)");
            compare(&source, &edited, 2, "refused")?;
            compare(
                &source,
                &edited.replace("return old", "return fresh"),
                2,
                "refused",
            )?;
        }
    }
    let source = "fn f() { let old = 99;\n let Some(old) = make::<{1+1}>() else { return; };\n consume(old);\n}\n";
    compare(
        source,
        &source
            .replace("Some(old)", "Some(fresh)")
            .replace("consume(old)", "consume(fresh)"),
        2,
        "refused",
    )?;
    let plain = "fn f() {\n let Some(old) = input else { return; };\n consume(old);\n}\n";
    compare(plain, &plain.replace("old", "fresh"), 2, "applied")
}

#[test]
fn a_shadowing_initializer_uses_the_outer_name() -> TestResult<()> {
    let source = "fn f() {\n    let old = input;\n    consume(old);\n    let old = wrap(old);\n    consume(old);\n}\n";
    let outer = source
        .replace("let old = input", "let fresh = input")
        .replacen("consume(old)", "consume(fresh)", 1)
        .replace("wrap(old)", "wrap(fresh)");
    compare(source, &outer, 2, "applied")?;
    local_tests::check(
        source,
        &outer.replace("let old = wrap", "let fresh = wrap"),
        PatternKind::Let,
        false,
    )?;
    let inner = source.replace(
        "let old = wrap(old);\n    consume(old)",
        "let fresh = wrap(old);\n    consume(fresh)",
    );
    compare(source, &inner, 4, "applied")
}

#[test]
fn partial_edits_differ_from_an_unchanged_binding() -> TestResult<()> {
    let source = "fn f() {\n    let old = input;\n    consume(old);\n}\n";
    compare(source, source, 2, "unchanged")?;
    let missed = source.replace("let old", "let fresh");
    let rename = BindingRename {
        line: 2,
        text: "    let old = input;",
        old:  "old",
        new:  "fresh",
    };
    let results = edits::compare(
        &ComparedSource::from(ComparisonSource::Text(source.to_owned())),
        &ComparedSource::from(ComparisonSource::Text(missed)),
        std::slice::from_ref(&rename),
        &RenamePairs::from(std::slice::from_ref(&rename)),
    );
    assert!(matches!(
        results.checks.get(&OwnedRename::from(&rename)),
        Some(Err(super::EditRefusal::MissedUse))
    ));
    for edited in [
        source.replace("consume(old)", "consume(fresh)"),
        source.replace("old", "fresh").replace("input", "other"),
    ] {
        compare(source, &edited, 2, "refused")?;
    }
    Ok(())
}

#[test]
fn each_match_arm_requires_its_own_rename() {
    let source =
        "fn f() { match input {\n    A(old) => consume(old),\n    B(old) => consume(old),\n} }\n";
    let edited = source
        .replace("A(old) => consume(old)", "A(alpha) => consume(alpha)")
        .replace("B(old) => consume(old)", "B(beta) => consume(beta)");
    let before = ComparedSource::from(ComparisonSource::Text(source.to_owned()));
    let after = ComparedSource::from(ComparisonSource::Text(edited));
    let renames = [
        BindingRename {
            line: 2,
            text: "    A(old) => consume(old),",
            old:  "old",
            new:  "alpha",
        },
        BindingRename {
            line: 3,
            text: "    B(old) => consume(old),",
            old:  "old",
            new:  "beta",
        },
    ];
    let results = edits::compare(
        &before,
        &after,
        &renames,
        &RenamePairs::from(renames.as_slice()),
    );
    assert!(results.explained);
    assert_eq!(results.checks.len(), 2);
    for rename in &renames {
        assert!(matches!(
            results.checks.get(&OwnedRename::from(rename)),
            Some(Ok(EditProof::Applied(_)))
        ));
    }
    let first = &renames[..1];
    let partial = edits::compare(&before, &after, first, &RenamePairs::from(first));
    assert!(!partial.explained);
    assert!(matches!(
        partial.checks.get(&OwnedRename::from(&first[0])),
        Some(Err(_))
    ));
}

#[test]
fn sibling_parameters_block_duplicate_names() -> TestResult<()> {
    for declaration in [
        "fn f(old: T, fresh: T) { consume(old); }",
        "let f = |old, fresh| consume(old);",
    ] {
        let source = format!("impl X {{\n    {declaration}\n}}\n");
        compare(&source, &source.replace("old", "fresh"), 2, "refused")?;
    }
    Ok(())
}

#[test]
fn generic_bounds_and_ambiguous_bodies_have_no_binding_scope() -> TestResult<()> {
    for source in [
        "impl X {\n    fn f<F: Fn(old)>(value: F) { consume(old); }\n}\n",
        "fn f() {\n    if let Some(old) = if ready { input } else { input } { consume(old); }\n}\n",
    ] {
        let rename = BindingRename {
            line: 2,
            text: source.lines().nth(1).ok_or("missing declaration")?,
            old:  "old",
            new:  "fresh",
        };
        assert!(
            BindingScan::read(source.to_owned())?
                .locate(&rename)
                .is_err(),
            "{source}"
        );
    }
    let source = "impl X {\n    fn f<F: Fn(T)>(old: F) { consume(old); }\n}\n";
    local_tests::check(
        source,
        &source.replace("old", "fresh"),
        PatternKind::FunctionParameter,
        true,
    )
}

#[test]
fn raw_names_and_encoded_braces_keep_the_old_use() -> TestResult<()> {
    for call in ["consume(r#old)", r#"println!("\x7bold\x7d")"#] {
        let source = format!("fn f() {{\n    let old = input;\n    {call};\n}}\n");
        compare(
            &source,
            &source.replace("let old", "let fresh"),
            2,
            "refused",
        )?;
    }
    Ok(())
}

#[test]
fn nested_items_and_macro_bindings_limit_outer_edits() -> TestResult<()> {
    let source =
        "fn f() {\n    let old = input;\n    fn inner() { consume(old); }\n    consume(old);\n}\n";
    let edited = source
        .replace("let old", "let fresh")
        .replace("\n    consume(old)", "\n    consume(fresh)");
    local_tests::check(source, &edited, PatternKind::Let, true)?;
    local_tests::check(
        source,
        &source.replace("old", "fresh"),
        PatternKind::Let,
        false,
    )?;
    for expression in [
        "vec![{ let old = 1; old }]",
        "matches!(input, Some(old) if old.ready())",
    ] {
        let source =
            format!("fn f() {{\n    let old = input;\n    {expression};\n    consume(old);\n}}\n");
        compare(&source, &source.replace("old", "fresh"), 2, "refused")?;
    }
    Ok(())
}

#[test]
fn code_mentions_and_links_follow_the_binding() -> TestResult<()> {
    let source = "fn f() {\n let old = 1;\n // `old` and [old] and [value](old).\n /* `old` /* nested `old` */ */\n /// `old`\n consume(old);\n}\n";
    local_tests::check(
        source,
        &source.replace("old", "fresh"),
        PatternKind::Let,
        true,
    )?;
    for prefix in [
        "",
        "pub ",
        "pub(crate) ",
        "#[inline]\npub ",
        "pub unsafe extern \"C\" ",
    ] {
        let source =
            format!("/// Use `old` and [old].\n{prefix}fn f(old: T) {{ consume(old); }}\n");
        let line = prefix.lines().filter(|line| line.starts_with('#')).count() + 2;
        compare(&source, &source.replace("old", "fresh"), line, "applied")?;
        compare(
            &source,
            &source
                .replace("f(old", "f(fresh")
                .replace("consume(old)", "consume(fresh)"),
            line,
            "refused",
        )?;
    }
    Ok(())
}

#[test]
fn stale_mentions_and_prose_prevent_a_proof() -> TestResult<()> {
    for comment in [
        "// `old`",
        "/// [old]",
        "/** [value](old) */",
        "/* `old` */",
    ] {
        let source = format!("fn f() {{\n let old = 1; {comment}\n consume(old);\n}}\n");
        let edited = source
            .replace("let old", "let fresh")
            .replace("consume(old)", "consume(fresh)");
        compare(&source, &edited, 2, "refused")?;
    }
    for comment in ["// Use old here.", "/// old is the input.", "/* old. */"] {
        let source = format!("fn f() {{\n let old = 1;\n {comment}\n consume(old);\n}}\n");
        compare(&source, &source.replace("old", "fresh"), 2, "refused")?;
    }
    Ok(())
}

fn check_comments(source: &str, edited: &str, line: usize, expected: bool) -> TestResult<()> {
    let rename = BindingRename {
        line,
        text: source.lines().nth(line - 1).ok_or("missing binding")?,
        old: "old",
        new: "fresh",
    };
    let before = BindingScan::read(source.to_owned())?;
    let after = BindingScan::read(edited.to_owned())?;
    let scope = before.locate(&rename).map_err(|_| "missing scope")?;
    let plan =
        CommentPlan::read(&before, &after, &scope, &rename).map_err(|_| "unexpected prose")?;
    let pairs = RenamePairs::from(std::slice::from_ref(&rename));
    let AlignmentProof::Proved(map) = alignment::binding_alignment(&before, &after, &pairs) else {
        return Err("missing alignment".into());
    };
    let bad = comment_plan::mismatches(&before, &after, &map.locations, std::iter::once(&plan));
    assert_eq!(bad.is_empty(), expected, "{edited}");
    let proof = edits::compare(
        &ComparedSource::Present(Ok(Box::new(before))),
        &ComparedSource::Present(Ok(Box::new(after))),
        std::slice::from_ref(&rename),
        &pairs,
    );
    assert_eq!(proof.explained, expected, "{edited}");
    Ok(())
}

#[test]
fn comment_edits_must_match_even_outside_the_scope() -> TestResult<()> {
    let source =
        "// unrelated\nfn f() {\n let old = 1;\n // `old` stays useful.\n consume(old);\n}\n";
    let edited = source.replace("old", "fresh");
    check_comments(source, &edited, 3, true)?;
    let plain = "fn f() { let old = 1; consume(old); }";
    let renamed = plain.replace("old", "fresh");
    for (target, expected) in [
        (renamed.clone(), true),
        (format!("{renamed} // added"), false),
    ] {
        let rename = BindingRename {
            line: 1,
            text: plain,
            old:  "old",
            new:  "fresh",
        };
        let bindings = std::slice::from_ref(&rename);
        let proof = edits::compare(
            &ComparedSource::from(ComparisonSource::Text(plain.to_owned())),
            &ComparedSource::from(ComparisonSource::Text(target)),
            bindings,
            &RenamePairs::from(bindings),
        );
        assert_eq!(proof.explained, expected);
    }
    for wrong in [
        edited.replace("unrelated", "changed"),
        edited.replace("stays useful", "is better"),
        edited.replace("// unrelated\n", ""),
        format!("{edited}// added\n"),
        edited.replace(" // `fresh` stays useful.\n", "").replace(
            " consume(fresh);",
            " consume(fresh); // `fresh` stays useful.",
        ),
    ] {
        check_comments(source, &wrong, 3, false)?;
    }
    let next =
        "fn f(old: T) { consume(old); }\n/// `old` belongs to the next function.\nfn other() {}\n";
    let changed = next
        .replace("f(old", "f(fresh")
        .replace("consume(old)", "consume(fresh)");
    compare(next, &changed, 1, "applied")?;
    check_comments(next, &changed, 1, true)?;
    check_comments(next, &changed.replace("`old`", "`fresh`"), 1, false)
}

#[test]
fn only_exact_mentions_change_in_comments_and_captures() -> TestResult<()> {
    let source = concat!(
        "struct AlertKind; fn alert_kind() {}\nfn f() {\n let alert = 1;\n",
        " // `alert` and `alert_count`; alerts, scopes, Alert, ALERT, alert-count, alert.rs, path/alert, ./alert, ../alert, alert::item.\n",
        " println!(\"{alert} {",
        "alert:?} {",
        "alert:>8} {alert_count} {alertx} {{alert}}\");\n consume(alert);\n}\n"
    );
    let edited = source
        .replace("let alert", "let fresh")
        .replace("`alert`", "`fresh`")
        .replace("consume(alert)", "consume(fresh)")
        .replace("\"{alert}", "\"{fresh}")
        .replace("{alert:", "{fresh:");
    compare_name(source, &edited, 3, "alert", "applied")?;
    for (old, new) in [
        ("alert_count", "fresh_count"),
        ("alerts", "freshs"),
        ("AlertKind", "FreshKind"),
        ("Alert", "Fresh"),
        ("ALERT", "FRESH"),
        ("alert_kind", "fresh_kind"),
        ("alert-count", "fresh-count"),
        ("alert.rs", "fresh.rs"),
        ("alertx", "freshx"),
    ] {
        compare_name(source, &edited.replace(old, new), 3, "alert", "refused")?;
    }
    Ok(())
}

#[test]
fn only_refactors_accept_a_qualified_field() -> TestResult<()> {
    let before = "Record::old";
    let after = "Record::number";
    assert!(matches!(
        SingleNameChange::read(before, after, NameChangePolicy::Binding),
        SingleNameChange::Unproved
    ));
    let SingleNameChange::Changed { old, new } =
        SingleNameChange::read(before, after, NameChangePolicy::Refactor)
    else {
        return Err("missing refactor".into());
    };
    assert_eq!((old, new), ("old", "number"));
    let text = "struct Record { old: usize }";
    let scan = BindingScan::read(text.to_owned())?;
    assert!(matches!(
        scan.declare(&BindingRename {
            line: 1,
            text,
            old,
            new
        }),
        Ok(Declaration::NonLocal)
    ));
    Ok(())
}
