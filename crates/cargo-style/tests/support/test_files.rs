//! Exercise the ticket read against a committed module tree.

use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

use super::TestResult;
use super::fixture_ledger;
use super::git_command;
use super::successful;
use super::test_process;
use super::test_process::TestProcess;

fn read(root: &Path, request: &Value) -> TestResult<Value> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global"))
        .args(["ticket", "checkpoint", "--repo"])
        .arg(root)
        .arg("--ledger")
        .arg(root.join("ledger.sqlite"));
    successful(&TestProcess::start(&mut command)?.output_with_input(&serde_json::to_vec(request)?)?)
}

fn setup(root: &Path) -> TestResult<Connection> {
    fs::create_dir_all(root.join("docs/style"))?;
    fs::create_dir_all(root.join("global/rust"))?;
    fs::write(
        root.join("docs/style/move.md"),
        "---\ntier: D\nfamily: modules\ninput_scope: file\n---\nMove tests.\n",
    )?;
    git_command::git_input(root, &["init", "-q", "--object-format=sha1"], &[])?;
    let db = fixture_ledger(
        &root.join("ledger.sqlite"),
        "CREATE TABLE ledger_revision(revision INTEGER);
        INSERT INTO ledger_revision VALUES(3);
        CREATE TABLE held_findings(finding_id TEXT PRIMARY KEY,rule TEXT DEFAULT 'local:docs/style/move.md',
        path TEXT DEFAULT 'src/widget_tests.rs',text TEXT DEFAULT '',after TEXT DEFAULT 'Move into lib.rs.',
        state TEXT DEFAULT 'unfiled',rule_blob TEXT DEFAULT 'pin',proposal TEXT DEFAULT '',created_at TEXT DEFAULT '',
        build_ticket TEXT DEFAULT '',duplicate_of TEXT DEFAULT '',anchor_commit TEXT DEFAULT '');
        CREATE TABLE rule_body_withdrawals(finding_id TEXT);
        CREATE TABLE fold_withdrawals(finding_id TEXT);",
    )?;
    Ok(db)
}

fn commit(root: &Path) -> TestResult<String> {
    git_command::git_input(root, &["add", "src", "docs"], &[])?;
    git_command::git_input(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "Declare modules",
        ],
        &[],
    )?;
    git_command::git_input(root, &["rev-parse", "HEAD"], &[])
}

#[test]
fn test_files_prefer_filed_members_and_use_their_anchor() -> TestResult<()> {
    let directory = test_process::private_directory("fold-");
    let root = directory.path();
    let db = setup(root)?;
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "#[cfg(test)] mod widget_tests;")?;
    fs::write(root.join("src/widget_tests.rs"), "")?;
    let anchor = commit(root)?;
    db.execute_batch("INSERT INTO held_findings(finding_id) VALUES ('a'),('b'),('c'),('d'),('e'),('f');
        UPDATE held_findings SET state='filed',proposal='decision.md' WHERE finding_id='b';
        UPDATE held_findings SET build_ticket='1' WHERE finding_id='c';
        UPDATE held_findings SET after='Move into owner.rs and lib.rs.' WHERE finding_id='d';
        UPDATE held_findings SET after='Replace widget_tests.rs with widget_tests/mod.rs.' WHERE finding_id='e';
        UPDATE held_findings SET after='Inline the tests.' WHERE finding_id='f';")?;
    db.execute(
        "UPDATE held_findings SET anchor_commit=? WHERE finding_id='b'",
        [&anchor],
    )?;
    let request = json!({"operation":"fold"});
    let reply = read(root, &request)?;
    let plan = &reply["folds"][0];
    assert_eq!(plan["first"], "b");
    assert_eq!(plan["members"], json!(["a", "b"]));
    assert_eq!(plan["anchor"], anchor);
    assert_eq!(
        plan["text"],
        "Move the whole file src/widget_tests.rs into the inline widget_tests module in src/lib.rs."
    );
    assert_eq!(
        read(root, &json!({"operation":"fold","id":"c"}))?["folds"],
        json!([])
    );
    fs::write(root.join("src/widget_tests.rs"), "fn test() {}")?;
    commit(root)?;
    assert_eq!(read(root, &json!({"operation":"fold","id":"a"}))?, reply);
    db.execute(
        "INSERT INTO held_findings(finding_id,state) VALUES (?,'built')",
        [plan["identity"].as_str().ok_or("missing id")?],
    )?;
    assert_eq!(read(root, &request)?["folds"], json!([]));
    db.execute_batch("UPDATE held_findings SET anchor_commit='';")?;
    assert_ne!(
        read(root, &request)?["folds"][0]["identity"],
        plan["identity"]
    );
    fs::write(
        root.join("src/lib.rs"),
        "#[cfg(test)] mod widget_tests; mod other;",
    )?;
    fs::write(
        root.join("src/other.rs"),
        r#"#[cfg(test)] #[path="widget_tests.rs"] mod other_tests;"#,
    )?;
    commit(root)?;
    assert_eq!(read(root, &request)?["folds"], json!([]));
    Ok(())
}

#[test]
fn test_files_restore_only_unrelated_members() -> TestResult<()> {
    let directory = test_process::private_directory("unfold-");
    let root = directory.path();
    let db = setup(root)?;
    db.execute_batch("INSERT INTO held_findings(finding_id,text,state) VALUES
        ('x','Move the whole file widget_tests.rs into the inline tests module in src/lib.rs.','filed'),
        ('y','Move the whole file split_tests.rs into the inline tests module in src/lib.rs.','unfiled'),
        ('z','Move the whole file built_tests.rs into the inline tests module in src/lib.rs.','built');
        INSERT INTO held_findings(finding_id,state,duplicate_of,after,proposal) VALUES
        ('a','withdrawn','x','Move into lib.rs.',''),('b','withdrawn','x','Move into owner.rs.',''),
        ('c','withdrawn','x','Split into widget_tests/mod.rs.','decision.md'),
        ('d','withdrawn','y','Split into split_tests/mod.rs.',''),('e','withdrawn','z','Split.','');")?;
    let request = json!({"operation":"unfold"});
    let reply = read(root, &request)?;
    assert_eq!(reply["restored"], json!(["b", "c", "d"]));
    assert_eq!(reply["withdrawn"], json!(["y"]));
    assert_eq!(
        reply["rules"],
        json!([{"rule":"local:docs/style/move.md","restored_unfiled":2,"restored_filed":1,"folds_kept":1,"folds_withdrawn":1}])
    );
    db.execute_batch("UPDATE held_findings SET duplicate_of='',state='unfiled' WHERE finding_id IN ('b','c','d');")?;
    let again = read(root, &request)?;
    assert_eq!(again["restored"], json!([]));
    assert_eq!(again["withdrawn"], json!([]));
    assert_eq!(again["rules"][0]["folds_kept"], 1);
    Ok(())
}

#[test]
fn test_files_resolve_supported_declarations_in_one_request() -> TestResult<()> {
    let directory = test_process::private_directory("fold-modules-");
    let root = directory.path();
    let db = setup(root)?;
    let cases = [
        (
            "census/herdr.rs",
            r#"#[cfg(test)] #[path = "herdr_tests.rs"] mod tests;"#,
            "census/herdr_tests.rs",
        ),
        (
            "census/hierarchy.rs",
            r#"#[cfg(test)] #[path = "hierarchy_file_tests.rs"] mod file_tests;"#,
            "census/hierarchy_file_tests.rs",
        ),
        (
            "render/mod.rs",
            r#"#[cfg(test)] #[path = "accounts_grid_tests.rs"] mod accounts_grid_tests;"#,
            "render/accounts_grid_tests.rs",
        ),
        (
            "render/mod.rs",
            r#"#[path = "drawn_frame_tests.rs"] #[cfg(test)] mod drawn_frame_tests;"#,
            "render/drawn_frame_tests.rs",
        ),
        (
            "render/mod.rs",
            "#[cfg(test)] mod word_contrast_tests;",
            "render/word_contrast_tests.rs",
        ),
        (
            "census/worker_dispatch/mod.rs",
            "#[cfg(test)] mod prompt_opening_tests;",
            "census/worker_dispatch/prompt_opening_tests.rs",
        ),
        (
            "census/scan/census.rs",
            r#"#[cfg(test)] #[path = "census_tests.rs"] mod tests;"#,
            "census/scan/census_tests.rs",
        ),
        (
            "census/scan/conditional.rs",
            r#"#[cfg(test)] #[path = "conditional_tests.rs"] mod tests;"#,
            "census/scan/conditional_tests.rs",
        ),
        (
            "owner.rs",
            "#[cfg(test)] mod plain_tests;",
            "owner/plain_tests.rs",
        ),
        ("lib.rs", "#[cfg(test)] mod root_tests;", "root_tests.rs"),
        ("main.rs", "#[cfg(test)] mod root_tests;", "root_tests.rs"),
    ];
    for (index, (parent, declaration, test)) in cases.iter().enumerate() {
        let folder = format!("case{index}/src");
        let base = root.join("src").join(&folder);
        for sub in ["census/scan", "census/worker_dispatch", "owner", "render"] {
            fs::create_dir_all(base.join(sub))?;
        }
        fs::write(base.join("../Cargo.toml"), "")?;
        if *parent != "main.rs" {
            fs::write(base.join("lib.rs"), "mod census; mod render; mod owner;")?;
        }
        fs::write(
            base.join("census/mod.rs"),
            r#"mod herdr; mod hierarchy; mod worker_dispatch; #[cfg_attr(test,allow(clippy::panic,reason="tests"))] pub(crate) mod scan;"#,
        )?;
        fs::write(
            base.join("census/scan/mod.rs"),
            r#"#![cfg_attr(test,cfg_attr(feature="scan",allow(dead_code)),doc="Scan")] pub(crate) mod census; pub(crate) mod conditional;"#,
        )?;
        fs::write(base.join(parent), declaration)?;
        fs::write(base.join(test), "")?;
        db.execute(
            "INSERT INTO held_findings(finding_id,path,after) VALUES (?,?,?)",
            [
                index.to_string(),
                format!("src/{folder}/{test}"),
                format!("Move into src/{folder}/{parent}."),
            ],
        )?;
    }
    commit(root)?;
    let reply = read(root, &json!({"operation":"fold"}))?;
    let folds = reply["folds"].as_array().ok_or("missing folds")?;
    assert_eq!(folds.len(), cases.len(), "{reply}");
    for (index, (parent, _, _)) in cases.iter().enumerate() {
        let expected = format!("in src/case{index}/src/{parent}.");
        assert!(
            folds.iter().any(|plan| plan["text"]
                .as_str()
                .is_some_and(|text| text.ends_with(&expected))),
            "{expected}"
        );
    }
    Ok(())
}

fn chain_folds(root_text: &str, chain: &str, owner: &str) -> TestResult<Value> {
    let directory = test_process::private_directory("fold-unreadable-");
    let root = directory.path();
    let db = setup(root)?;
    fs::create_dir_all(root.join("src/chain/owner"))?;
    fs::write(root.join("src/lib.rs"), format!("{root_text} mod chain;"))?;
    fs::write(root.join("src/chain/mod.rs"), format!("{chain} mod owner;"))?;
    fs::write(
        root.join("src/chain/owner.rs"),
        format!("{owner} #[cfg(test)] mod widget_tests;"),
    )?;
    fs::write(root.join("src/chain/owner/widget_tests.rs"), "")?;
    commit(root)?;
    db.execute_batch("INSERT INTO held_findings(finding_id,path,after) VALUES ('a','src/chain/owner/widget_tests.rs','Move into owner.rs.');")?;
    Ok(read(root, &json!({"operation":"fold"}))?["folds"].take())
}

fn refused_chain(root_text: &str, chain: &str, owner: &str) -> TestResult<()> {
    assert_eq!(chain_folds(root_text, chain, owner)?, json!([]));
    Ok(())
}

#[test]
fn test_files_fold_a_readable_chain() -> TestResult<()> {
    let folds = chain_folds("", "", "")?;
    assert_eq!(folds[0]["members"], json!(["a"]));
    assert_eq!(
        folds[0]["text"],
        "Move the whole file src/chain/owner/widget_tests.rs into the inline widget_tests module in src/chain/owner.rs."
    );
    Ok(())
}

#[test]
fn test_files_require_readable_root_items() -> TestResult<()> { refused_chain("unknown;", "", "") }

#[test]
fn test_files_require_readable_chain_items() -> TestResult<()> { refused_chain("", "unknown;", "") }

#[test]
fn test_files_require_readable_declaring_items() -> TestResult<()> {
    refused_chain("", "", "unknown;")
}

#[test]
fn test_files_check_inner_attributes_in_inline_modules() -> TestResult<()> {
    refused_chain("", "mod nested { #![custom_macro] }", "")
}
