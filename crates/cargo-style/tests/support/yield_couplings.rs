//! Compare the ticket read with the proposal yield cases in `test_style_ledger_tickets.py`.

use std::fs;
use std::process::Command;

use serde_json::json;

use super::TestResult;
use super::fixture_ledger;
use super::git_command;
use super::successful;
use super::test_process;
use super::test_process::TestProcess;

type Finding = (&'static str, &'static str, &'static str);
const KEPT: Finding = (
    "crates/alpha/src/a.rs",
    "rename",
    "Rename src/a.rs to src/first.rs",
);
const FREED: Finding = (
    "crates/alpha/src/b.rs",
    "rename",
    "Rename src/b.rs to src/second.rs",
);
const CONSUMER: Finding = ("crates/alpha/src/consumer.rs", "type", "u64");
const PRODUCER: Finding = ("crates/beta/src/producer.rs", "type", "u64");

fn check(
    kept: Finding,
    freed: Finding,
    files: &[(&str, &str)],
    expected: &[&str],
) -> TestResult<()> {
    let root = test_process::private_directory("yield-couplings-");
    let repo = root.path();
    git_command::git_input(repo, &["init", "-q"], b"")?;
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\nmembers=['crates/alpha','crates/beta','crates/gamma']\n",
    )?;
    for name in ["alpha", "beta", "gamma"] {
        let folder = repo.join("crates").join(name);
        fs::create_dir_all(folder.join("src"))?;
        fs::write(
            folder.join("Cargo.toml"),
            format!("[package]\nname='{name}'\nversion='0.1.0'\n"),
        )?;
        fs::write(folder.join("src/lib.rs"), "")?;
    }
    let defaults = [
        (KEPT.0, "pub fn alpha() {}\n"),
        (FREED.0, "pub fn beta() {}\n"),
        (
            "crates/alpha/src/c.rs",
            "pub const BAR: char = '\\u{2580}';\npub const TAB: u8 = b'\\x7f';\n",
        ),
        (
            "crates/alpha/src/other.rs",
            "#[cfg(test)]\nmod tests { use super::*; use std::collections::*; }\n",
        ),
    ];
    for (path, text) in defaults.iter().chain(files) {
        fs::write(repo.join(path), text)?;
    }
    git_command::git_input(repo, &["add", "."], b"")?;
    git_command::git_input(
        repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "base",
        ],
        b"",
    )?;
    let commit = git_command::git_input(repo, &["rev-parse", "HEAD"], b"")?;
    let database = repo.join("ledger.sqlite");
    let db = fixture_ledger(
        &database,
        "CREATE TABLE held_findings(finding_id TEXT PRIMARY KEY,path TEXT,kind TEXT,after TEXT)",
    )?;
    for (id, (path, kind, after)) in [("kept", kept), ("freed", freed)] {
        db.execute(
            "INSERT INTO held_findings VALUES(?,?,?,?)",
            [id, path, kind, after],
        )?;
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .args(["ticket", "yield-path", "--repo"])
        .arg(repo)
        .arg("--ledger")
        .arg(database);
    let mut request =
        json!({"operation":"yield_couplings","commit":commit,"kept":["kept"],"freed":["freed"]});
    let output =
        TestProcess::start(&mut command)?.output_with_input(&serde_json::to_vec(&request)?)?;
    assert_eq!(successful(&output)?, json!(expected), "{files:?}");
    if expected.is_empty() {
        let original =
            git_command::git_input(repo, &["rev-parse", "HEAD:crates/alpha/src/b.rs"], b"")?;
        let replacement = git_command::git_input(
            repo,
            &["hash-object", "-w", "--stdin"],
            b"fn changed() { crate::a::alpha(); }",
        )?;
        git_command::git_input(repo, &["replace", &original, &replacement], b"")?;
        let changed =
            TestProcess::start(&mut command)?.output_with_input(&serde_json::to_vec(&request)?)?;
        assert_eq!(
            successful(&changed)?,
            json!(["crates/alpha/src/b.rs names a, a module that kept renames"])
        );
        request["commit"] = json!("missing-revision");
        let failed =
            TestProcess::start(&mut command)?.output_with_input(&serde_json::to_vec(&request)?)?;
        assert!(!failed.status.success());
    }
    Ok(())
}

#[test]
fn independent_mounts() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[
            (
                "crates/alpha/src/other.rs",
                "#[cfg(test)]\nmod tests {\n    use super::*;\n    use std::collections::*;\n}\n#[path = \"c.rs\"]\nmod again;\n#[path = \".\"]\nmod folded {\n    #[path = \"c.rs\"]\n    mod again;\n}\n#[path = \"../../beta/src/helper.rs\"]\nmod helper;\n",
            ),
            ("crates/beta/src/helper.rs", "pub fn help() {}\n"),
            (
                "crates/beta/src/other.rs",
                "#[path = \"../../../vendor/third-party/src/lib.rs\"]\nmod third;\n",
            ),
        ],
        &[],
    )
}

#[test]
fn non_file_findings() -> TestResult<()> {
    check(
        CONSUMER,
        ("crates/alpha/src/producer.rs", "type", "u64"),
        &[
            (
                "crates/alpha/src/lib.rs",
                "mod producer; mod consumer;\npub use producer::make;\n",
            ),
            (
                "crates/alpha/src/producer.rs",
                "pub fn make() -> u32 { 1 }\n",
            ),
            (
                "crates/alpha/src/consumer.rs",
                "pub fn take() -> u32 { crate::make() }\n",
            ),
        ],
        &[
            "freed is not a file rename, and crates/alpha holds a freed and a kept finding",
            "kept is not a file rename, and crates/alpha holds a freed and a kept finding",
        ],
    )
}

#[test]
fn qualified_name() -> TestResult<()> {
    check(
        KEPT,
        ("crates/alpha/src/b.rs", "rename", "Shape::Square"),
        &[],
        &["freed is not a file rename, and crates/alpha holds a freed and a kept finding"],
    )
}

#[test]
fn old_reference() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[(
            "crates/alpha/src/b.rs",
            "pub fn beta() { crate::a::alpha() }\n",
        )],
        &["crates/alpha/src/b.rs names a, a module that kept renames"],
    )
}

#[test]
fn new_reference() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[("crates/alpha/src/b.rs", "pub fn first() {}\n")],
        &["crates/alpha/src/b.rs names first, a module that kept renames"],
    )
}

#[test]
fn same_target() -> TestResult<()> {
    check(
        KEPT,
        (
            "crates/alpha/src/b.rs",
            "rename",
            "Rename src/b.rs to src/first.rs",
        ),
        &[],
        &["freed and kept both rename to or from first"],
    )
}

#[test]
fn freed_takes_old_name() -> TestResult<()> {
    check(
        KEPT,
        (
            "crates/alpha/src/b.rs",
            "rename",
            "Rename src/b.rs to src/a.rs",
        ),
        &[],
        &["freed and kept both rename to or from a"],
    )
}

#[test]
fn kept_takes_old_name() -> TestResult<()> {
    check(
        (
            "crates/alpha/src/a.rs",
            "rename",
            "Rename src/a.rs to src/b.rs",
        ),
        FREED,
        &[],
        &["freed and kept both rename to or from b"],
    )
}

#[test]
fn public_use() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[(
            "crates/alpha/src/lib.rs",
            "mod a; mod b; mod c; mod other;\npub use a::alpha;\n",
        )],
        &["crates/alpha/src/lib.rs re-exports a"],
    )
}

#[test]
fn parent_glob() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[("crates/alpha/src/other.rs", "use super::*;\n")],
        &["crates/alpha/src/other.rs glob-imports crate"],
    )
}

#[test]
fn macro_rules_item() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[("crates/alpha/src/c.rs", "macro_rules! made { () => {} }\n")],
        &["crates/alpha/src/c.rs holds macro_rules"],
    )
}

#[test]
fn included_file() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[("crates/alpha/src/c.rs", "include!(\"made.rs\");\n")],
        &["crates/alpha/src/c.rs holds include"],
    )
}

#[test]
fn direct_mount() -> TestResult<()> {
    check(
        CONSUMER,
        PRODUCER,
        &[(
            "crates/alpha/src/lib.rs",
            "#[path = \"../../beta/src/producer.rs\"]\nmod producer;\nmod consumer;\n",
        )],
        &[
            "crates/alpha/src/lib.rs mounts crates/beta/src/producer.rs, a file outside crates/alpha",
        ],
    )
}

#[test]
fn conditional_mount() -> TestResult<()> {
    check(
        CONSUMER,
        PRODUCER,
        &[(
            "crates/alpha/src/lib.rs",
            "#[cfg_attr(all(), cfg_attr(test, path = \"../../beta/src/producer.rs\"))]\nmod producer;\n",
        )],
        &[
            "crates/alpha/src/lib.rs mounts crates/beta/src/producer.rs, a file outside crates/alpha",
        ],
    )
}

#[test]
fn third_party_mount() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[(
            "crates/beta/src/lib.rs",
            "#[path = \"../../alpha/src/b.rs\"]\nmod b;\n",
        )],
        &["crates/beta/src/lib.rs mounts crates/alpha/src/b.rs, a file outside crates/beta"],
    )
}

#[test]
fn non_rust_mount() -> TestResult<()> {
    check(
        CONSUMER,
        PRODUCER,
        &[
            (
                "crates/alpha/src/lib.rs",
                "#[path = \"mount.inc\"]\nmod mount;\n",
            ),
            (
                "crates/alpha/src/mount.inc",
                "#[path = \"../../beta/src/producer.rs\"]\nmod producer;\n",
            ),
        ],
        &["crates/alpha/src/lib.rs mounts crates/alpha/src/mount.inc, which is not a .rs file"],
    )
}

#[test]
fn external_folder() -> TestResult<()> {
    check(
        CONSUMER,
        PRODUCER,
        &[(
            "crates/alpha/src/lib.rs",
            "#[path = \"../../beta/src\"]\nmod mounted {\n    mod producer;\n}\n",
        )],
        &["crates/alpha/src/lib.rs mounts crates/beta/src, a folder outside crates/alpha"],
    )
}

#[test]
fn nested_mount() -> TestResult<()> {
    check(
        CONSUMER,
        PRODUCER,
        &[(
            "crates/alpha/src/lib.rs",
            "#[path = \"a/b\"]\nmod up {\n    #[path = \"../../../../beta/src/producer.rs\"]\n    mod producer;\n}\n",
        )],
        &[
            "crates/alpha/src/lib.rs mounts crates/beta/src/producer.rs, a file outside crates/alpha",
        ],
    )
}

#[test]
fn inactive_attribute() -> TestResult<()> {
    check(
        CONSUMER,
        PRODUCER,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/alpha\", \"crates/beta\", \"crates/gamma\"]\nresolver = \"2\"\n",
            ),
            (
                "crates/gamma/Cargo.toml",
                "[package]\nname = \"gamma\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "crates/gamma/src/lib.rs",
                "#[cfg_attr(any(), path = \".\")]\npub mod deep {\n    #[path = \"../../../beta/src/producer.rs\"]\n    pub mod producer;\n}\n",
            ),
        ],
        &[
            "crates/gamma/src/lib.rs mounts crates/beta/src/producer.rs, a file outside crates/gamma",
        ],
    )
}

#[test]
fn mounted_in_freed_file() -> TestResult<()> {
    check(
        PRODUCER,
        CONSUMER,
        &[(
            "crates/alpha/src/consumer.rs",
            "#[path = \"../../beta/src/helper.rs\"]\nmod helper;\n",
        )],
        &[
            "crates/alpha/src/consumer.rs mounts crates/beta/src/helper.rs, a file outside crates/alpha",
        ],
    )
}

#[test]
fn mounted_export() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[
            (
                "crates/alpha/src/other.rs",
                "#[path = \"../../beta/src/helper.rs\"]\nmod helper;\n",
            ),
            ("crates/beta/src/helper.rs", "pub use crate::a::alpha;\n"),
        ],
        &["crates/beta/src/helper.rs re-exports a"],
    )
}

#[test]
fn mounted_glob() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[
            (
                "crates/alpha/src/other.rs",
                "#[path = \"../../beta/src/helper.rs\"]\nmod helper;\n",
            ),
            ("crates/beta/src/helper.rs", "use crate::*;\n"),
        ],
        &["crates/beta/src/helper.rs holds a glob use that the scan cannot resolve"],
    )
}

#[test]
fn outside_repository() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[(
            "crates/alpha/src/lib.rs",
            "mod a; mod b; mod c; mod other;\n#[path = \"../../../../outside.rs\"]\nmod outside;\n",
        )],
        &["crates/alpha/src/lib.rs mounts ../outside.rs, a file outside crates/alpha"],
    )
}

#[test]
fn macro_attribute() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[(
            "crates/beta/src/other.rs",
            "macro_rules! mount { () => { #[path = \"x.rs\"] mod x; } }\n",
        )],
        &["crates/beta/src/other.rs holds a path attribute in a macro"],
    )
}

#[test]
fn computed_path() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[(
            "crates/beta/src/other.rs",
            "#[path = concat!(\"x\", \".rs\")]\nmod x;\n",
        )],
        &["crates/beta/src/other.rs holds a path attribute that is not a relative string"],
    )
}

#[test]
fn unreadable_code() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[("crates/alpha/src/c.rs", "pub fn odd() { \\ }\n")],
        &["crates/alpha/src/c.rs does not tokenize"],
    )
}

#[test]
fn non_module_source() -> TestResult<()> {
    check(
        KEPT,
        (
            "crates/alpha/src/bin/b.rs",
            "rename",
            "Rename src/bin/b.rs to src/bin/second.rs",
        ),
        &[],
        &["crates/alpha/src/bin/b.rs is not a module file of crates/alpha"],
    )
}

#[test]
fn reasons_keep_order_and_remove_repeats() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[
            (FREED.0, "fn first() { a(); }"),
            (
                "crates/alpha/src/lib.rs",
                "pub use a::alpha; pub use a::beta; use super::*; macro made() {}",
            ),
        ],
        &[
            "crates/alpha/src/b.rs names a, a module that kept renames",
            "crates/alpha/src/b.rs names first, a module that kept renames",
            "crates/alpha/src/lib.rs holds macro",
            "crates/alpha/src/lib.rs re-exports a",
            "crates/alpha/src/lib.rs holds a glob use that the scan cannot resolve",
        ],
    )
}

#[test]
fn glob_inside_macro() -> TestResult<()> {
    check(
        KEPT,
        FREED,
        &[("crates/alpha/src/lib.rs", "make! { use super::*; }")],
        &["crates/alpha/src/lib.rs holds a glob use that the scan cannot read"],
    )
}

#[test]
fn independent_edit_paths_and_blocked_needs() -> TestResult<()> {
    for blocked in [false, true] {
        let root = test_process::private_directory("yield-needs-");
        let path = root.path().join("db");
        let db = super::edit_fixture(&path)?;
        let mut request = super::edit(&json!({"action":"yield-findings","named":["finding"],
            "paths":{"finding":["src/lib.rs"],"b":["b.rs"],"c":["c.rs"],"d":["d.rs"]}}));
        if blocked {
            db.execute_batch(
                "INSERT INTO blocked_finding_needs VALUES('finding','shared.rs'),('b','shared.rs')",
            )?;
            request["edit"]["paths"]["finding"] = json!(["src/lib.rs", "shared.rs"]);
            request["edit"]["paths"]["b"] = json!(["b.rs", "shared.rs"]);
        }
        assert_eq!(
            successful(&super::call(&path, "yield-findings", &request)?)?["status"],
            "applied"
        );
        let ids: String = db.query_row("SELECT finding_ids FROM tickets", [], |row| row.get(0))?;
        assert_eq!(
            ids,
            if blocked {
                r#"["c", "d"]"#
            } else {
                r#"["b", "c", "d"]"#
            }
        );
    }
    Ok(())
}

#[test]
fn changed_need_and_new_reference_prevent_release() -> TestResult<()> {
    let root = test_process::private_directory("yield-change-");
    let path = root.path().join("db");
    let db = super::edit_fixture(&path)?;
    let mut request = super::edit(&json!({"action":"yield-findings","named":["finding"],
        "paths":{"finding":["src/lib.rs"],"b":["b.rs"],"c":["c.rs"],"d":["d.rs"]}}));
    db.execute_batch("UPDATE ledger_revision SET revision=2")?;
    assert!(
        !super::call(&path, "yield-findings", &request)?
            .status
            .success()
    );
    request["revision"] = json!(2);
    request["edit"]["paths"]["finding"] = json!(["src/lib.rs", "b.rs", "c.rs", "d.rs"]);
    assert!(
        !super::call(&path, "yield-findings", &request)?
            .status
            .success()
    );
    let count: i64 = db.query_row("SELECT COUNT(*) FROM ticket_finding_yields", [], |row| {
        row.get(0)
    })?;
    assert_eq!(count, 0);
    Ok(())
}
