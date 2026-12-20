//! Check decisions without changing the ticket.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

use super::git_command;
use super::process;
use super::process::TestResult;
use super::successful;

const DROP: &str =
    "1: the yield frees every finding; drop the ticket with style_ledger.py ticket drop";

fn commit(repo: &Path, text: &str) -> TestResult<String> {
    fs::write(repo.join("src/c.rs"), text)?;
    git_command::git_input(repo, &["add", "src"], b"")?;
    git_command::git_input(
        repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "change",
        ],
        b"",
    )?;
    git_command::git_input(repo, &["rev-parse", "HEAD"], b"")
}

fn setup(repo: &Path) -> TestResult<Connection> {
    git_command::git_input(repo, &["init", "-q"], b"")?;
    fs::create_dir(repo.join("src"))?;
    fs::write(repo.join("src/a.rs"), "pub fn alpha() {}")?;
    fs::write(repo.join("src/b.rs"), "pub fn beta() {}")?;
    let tip = commit(repo, "")?;
    let db = Connection::open(repo.join("db"))?;
    db.execute_batch(r#"
        CREATE TABLE tickets(id,state,kind,base,files,finding_ids);
        INSERT INTO tickets VALUES('1','assigned','proposal','','["src/a.rs"]','["a","b"]');
        CREATE TABLE ledger_revision(revision);
        INSERT INTO ledger_revision VALUES(4);
        CREATE TABLE ticket_publications(ticket);
        CREATE TABLE ticket_yields(ticket,path);
        CREATE TABLE ticket_finding_yields(ticket,finding_id);
        CREATE TABLE sync(id,tip);
        CREATE TABLE finding_needs(finding_id,path);
        CREATE TABLE blocked_finding_needs(finding_id,path);
        CREATE TABLE held_findings(finding_id,path,kind,before,after);
        INSERT INTO held_findings VALUES('a','src/a.rs','rename','Alpha','Rename src/a.rs to src/first.rs'),
        ('b','src/b.rs','rename','Beta','Rename src/b.rs to src/second.rs'),
        ('c','src/c.rs','type','u8','u16'),('d','src/d.rs','type','u8','u16');"#)?;
    db.execute("INSERT INTO sync VALUES(1,?)", [tip])?;
    Ok(db)
}

fn read(repo: &Path, request: &Value) -> TestResult<Output> {
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    let action = if request["operation"] == "files_naming" {
        "checkpoint"
    } else if request["operation"] == "yield_path" {
        "yield-path"
    } else {
        "yield-findings"
    };
    command
        .args(["ticket", action, "--repo"])
        .arg(repo)
        .arg("--ledger")
        .arg(repo.join("db"));
    Ok(process::start(&mut command)?.output_with_input(&serde_json::to_vec(request)?)?)
}

fn path(file: &str) -> Value { json!({"operation":"yield_path","id":"1","path":file}) }
fn names(ids: &[&str]) -> Value { json!({"operation":"yield_findings","id":"1","named":ids}) }
fn refuse(output: &Output, reason: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), reason);
}

#[test]
fn path_checks_ticket_and_membership() -> TestResult<()> {
    let root = fixture_tempdir("yield-path-");
    let repo = root.path();
    let db = setup(repo)?;
    for (sql, file, reason) in [
        (
            "",
            "../bad",
            "path must be relative to the repository: ../bad",
        ),
        ("", "/bad", "path must be relative to the repository: /bad"),
        ("", "x", "1: no finding of the ticket is at x"),
        (
            "UPDATE tickets SET state='queued'",
            "x",
            "1: cannot yield from queued",
        ),
        (
            "UPDATE tickets SET state='checkpointed'",
            "x",
            "1: cannot yield from checkpointed",
        ),
        (
            "UPDATE tickets SET state='assigned',kind='structure'",
            "x",
            "1: cannot yield a structure ticket",
        ),
        (
            "UPDATE tickets SET kind='read'",
            "x",
            "1: x is not in ticket files",
        ),
        (
            "UPDATE tickets SET kind='proposal';UPDATE held_findings SET path='x'",
            "x",
            "1: x holds every finding the ticket has left; drop the ticket with style_ledger.py ticket drop",
        ),
        ("DELETE FROM held_findings", "x", "unknown held finding a"),
        (
            "INSERT INTO ticket_publications VALUES('1')",
            "x",
            "1: publication is pending",
        ),
        ("DELETE FROM tickets", "x", "unknown ticket 1"),
    ] {
        db.execute_batch(sql)?;
        refuse(&read(repo, &path(file))?, reason);
    }
    Ok(())
}

#[test]
fn read_ticket_and_recorded_yields_release_nothing() -> TestResult<()> {
    let root = fixture_tempdir("yield-repeat-");
    let repo = root.path();
    let db = setup(repo)?;
    db.execute_batch("UPDATE tickets SET kind='read',finding_ids='[]'")?;
    let request = path("./src//a.rs");
    assert_eq!(
        successful(&read(repo, &request)?)?,
        json!({"status":"ready","revision":4,"path":"src/a.rs","freed":[],"kept":[]})
    );
    db.execute_batch("INSERT INTO ticket_yields VALUES('1','src/a.rs'); INSERT INTO ticket_finding_yields VALUES('1','a')")?;
    for request in [request, names(&["a", "a"])] {
        assert_eq!(successful(&read(repo, &request)?)?["status"], "matching");
    }
    Ok(())
}

#[test]
fn proposal_uses_base_or_current_tip() -> TestResult<()> {
    let root = fixture_tempdir("yield-sync-");
    let repo = root.path();
    let db = setup(repo)?;
    let request = path("src/b.rs");
    let first = successful(&read(repo, &request)?)?;
    assert_eq!(first["freed"], json!(["b"]));
    assert_eq!(first["kept"], json!(["a"]));
    let moved = commit(repo, "macro_rules! made { () => {} }")?;
    db.execute("UPDATE sync SET tip=?", [moved])?;
    refuse(
        &read(repo, &request)?,
        "1: a kept finding can need a finding at src/b.rs, so the ticket cannot yield it; drop the ticket instead: src/c.rs holds macro_rules",
    );
    db.execute("UPDATE tickets SET base=?", [first["commit"].as_str()])?;
    assert_eq!(successful(&read(repo, &request)?)?, first);
    Ok(())
}

#[test]
fn named_refusals_preserve_the_ticket() -> TestResult<()> {
    let root = fixture_tempdir("yield-refuse-");
    let repo = root.path();
    let db = setup(repo)?;
    refuse(
        &read(repo, &names(&[]))?,
        "1: name at least one finding to yield",
    );
    refuse(
        &read(repo, &names(&["c"]))?,
        "c: finding does not belong to ticket 1",
    );
    db.execute_batch("UPDATE tickets SET state='queued'")?;
    let request = names(&["a"]);
    refuse(
        &read(repo, &request)?,
        "1: yielding findings requires an assigned proposal ticket",
    );
    db.execute_batch("UPDATE tickets SET state='assigned'; UPDATE held_findings SET path='src/common.rs',kind='type'")?;
    refuse(&read(repo, &request)?, DROP);
    db.execute_batch("UPDATE sync SET tip='1111111111111111111111111111111111111111'")?;
    refuse(
        &read(repo, &request)?,
        "git cat-file failed (exit 128) ('-e', '1111111111111111111111111111111111111111^{tree}')",
    );
    db.execute_batch("DELETE FROM sync")?;
    refuse(&read(repo, &request)?, "no synced tip; run set-tip first");
    Ok(())
}

#[test]
fn named_closure_follows_blocked_needs_in_order() -> TestResult<()> {
    let root = fixture_tempdir("yield-order-");
    let repo = root.path();
    let db = setup(repo)?;
    db.execute_batch(
        r#"UPDATE tickets SET finding_ids='["a","b","c","d"]';
        UPDATE held_findings SET kind='type';
        INSERT INTO blocked_finding_needs VALUES('a','shared.rs'),('b','shared.rs');
        INSERT INTO finding_needs VALUES('c','src/b.rs');"#,
    )?;
    let result = successful(&read(repo, &names(&["a", "a"]))?)?;
    assert_eq!(result["named"], json!(["a"]));
    assert_eq!(result["kept"], json!(["d"]));
    assert_eq!(
        result["freed"],
        json!([
        {"finding_id":"a","reason":"named"},
        {"finding_id":"b","reason":"coupled through shared.rs"},
        {"finding_id":"c","reason":"coupled through src/b.rs"}])
    );
    db.execute_batch("INSERT INTO ticket_finding_yields VALUES('1','a'); UPDATE tickets SET finding_ids='[\"b\",\"c\",\"d\"]'")?;
    let repeat = successful(&read(repo, &names(&["a", "c", "b"]))?)?;
    assert_eq!(repeat["named"], json!(["c", "b"]));
    assert_eq!(repeat["freed"][0]["finding_id"], "c");
    Ok(())
}

#[test]
fn new_need_changes_the_decision() -> TestResult<()> {
    let root = fixture_tempdir("yield-need-");
    let repo = root.path();
    let db = setup(repo)?;
    let request = names(&["a"]);
    let first = successful(&read(repo, &request)?)?;
    assert_eq!(first["kept"], json!(["b"]));
    assert_eq!(first["paths"]["a"], json!(["src/a.rs", "src/first.rs"]));
    db.execute_batch(
        "INSERT INTO finding_needs VALUES('b','src/a.rs'); UPDATE ledger_revision SET revision=5",
    )?;
    refuse(&read(repo, &request)?, DROP);
    Ok(())
}

#[test]
fn new_reference_after_base_couples_the_findings() -> TestResult<()> {
    let root = fixture_tempdir("yield-reference-");
    let repo = root.path();
    let db = setup(repo)?;
    db.execute_batch(
        r#"UPDATE tickets SET base=(SELECT tip FROM sync),finding_ids='["a","c"]';
        UPDATE held_findings SET before='Outcome::Old',after='Outcome::New' WHERE finding_id='a';"#,
    )?;
    let request = names(&["c"]);
    assert_eq!(successful(&read(repo, &request)?)?["kept"], json!(["a"]));
    let tip = commit(repo, "fn added() { use crate::Outcome::Old; }")?;
    db.execute("UPDATE sync SET tip=?", [tip])?;
    refuse(&read(repo, &request)?, DROP);
    Ok(())
}

#[test]
fn a_symlink_target_does_not_couple_findings() -> TestResult<()> {
    let root = fixture_tempdir("yield-link-");
    let repo = root.path();
    let db = setup(repo)?;
    db.execute_batch(
        r#"UPDATE tickets SET finding_ids='["a","c"]';
        INSERT INTO finding_needs VALUES('c','src/x.rs');"#,
    )?;
    let link = repo.join("src/x.rs");
    symlink("a.rs", &link)?;
    let tip = commit(repo, "")?;
    db.execute("UPDATE sync SET tip=?", [tip])?;
    let request = names(&["c"]);
    let reply = successful(&read(repo, &request)?)?;
    assert_eq!(reply["kept"], json!(["a"]));
    assert_eq!(reply["paths"]["a"], json!(["src/a.rs", "src/first.rs"]));

    fs::remove_file(&link)?;
    fs::write(&link, "mod a;")?;
    let regular = commit(repo, "")?;
    db.execute("UPDATE sync SET tip=?", [regular])?;
    refuse(&read(repo, &request)?, DROP);
    Ok(())
}

#[test]
fn files_naming_groups_regular_files_in_request_order() -> TestResult<()> {
    let root = fixture_tempdir("ticket-search-");
    let repo = root.path();
    let _db = setup(repo)?;
    let text = "old old2 _old other";
    let executable = repo.join("src/run.rs");
    fs::write(&executable, text)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    fs::write(repo.join("src/note.md"), "other extra")?;
    fs::write(repo.join("src/skip.txt"), text)?;
    fs::write(repo.join("src/raw.rs"), b"\xffold")?;
    symlink("old", repo.join("src/x.rs"))?;
    let tip = commit(repo, text)?;
    let mut request = json!({"operation":"files_naming","commit":tip,"files":"rust",
        "word_class":"ascii","names":["other","old","absent","old","ol","extra"]});
    let reply = successful(&read(repo, &request)?)?;
    assert_eq!(reply["commit"], tip);
    let old = json!(["src/c.rs", "src/raw.rs", "src/run.rs"]);
    assert_eq!(
        reply["paths"],
        json!([["src/c.rs", "src/run.rs"], old, [], old, [], []])
    );
    request["files"] = json!("rust_and_markdown");
    request["word_class"] = json!("posix_alnum");
    let both = successful(&read(repo, &request)?)?;
    assert_eq!(
        both["paths"],
        json!([
            ["src/c.rs", "src/note.md", "src/run.rs"],
            old,
            [],
            old,
            [],
            ["src/note.md"]
        ])
    );
    Ok(())
}

#[test]
fn files_naming_requires_missing_blobs_only_for_negative_answers() -> TestResult<()> {
    let root = fixture_tempdir("ticket-search-missing-");
    let repo = root.path();
    let _db = setup(repo)?;
    let blob = git_command::git_input(repo, &["rev-parse", "HEAD:src/a.rs"], b"")?;
    let (dir, file) = blob.split_at_checked(2).ok_or("short object id")?;
    fs::remove_file(repo.join(".git/objects").join(dir).join(file))?;
    let mut request = json!({"operation":"files_naming","commit":"HEAD","files":"rust",
        "word_class":"ascii","names":["beta"]});
    assert_eq!(
        successful(&read(repo, &request)?)?["paths"],
        json!([["src/b.rs"]])
    );
    request["names"] = json!(["beta", "absent"]);
    refuse(
        &read(repo, &request)?,
        &format!("cannot find source blob {blob}"),
    );
    request["commit"] = json!("bad-ref");
    refuse(
        &read(repo, &request)?,
        r#"cannot resolve search commit "bad-ref""#,
    );
    Ok(())
}

#[test]
fn missing_markdown_does_not_block_a_rust_only_module_search() -> TestResult<()> {
    let root = fixture_tempdir("yield-markdown-");
    let repo = root.path();
    let db = setup(repo)?;
    fs::write(repo.join("src/note.md"), "note")?;
    let tip = commit(repo, "fn f() { use Outcome::Old; }")?;
    db.execute("UPDATE sync SET tip=?", [tip])?;
    db.execute_batch(
        "UPDATE held_findings SET before='Outcome::Old',after='Outcome::New' WHERE finding_id='b'",
    )?;
    let blob = git_command::git_input(repo, &["rev-parse", "HEAD:src/note.md"], b"")?;
    let (dir, file) = blob.split_at_checked(2).ok_or("short object id")?;
    fs::remove_file(repo.join(".git/objects").join(dir).join(file))?;
    let reply = successful(&read(repo, &names(&["a"]))?)?;
    assert_eq!(reply["kept"], json!(["b"]));
    assert_eq!(reply["paths"]["b"], json!(["src/b.rs", "src/c.rs"]));
    Ok(())
}
