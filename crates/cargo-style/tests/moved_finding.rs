//! Keep approved findings open when code moves or the old file disappears.

#[path = "support/search.rs"]
mod search;
#[path = "support/parity.rs"]
mod support;

use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;
use support::TestResult;
use support::test_process;

const PATH: &str = "crates/alpha/src/lib.rs";
const FILE: &str = "crates/alpha/src/other.rs";
const TESTS: &str = "crates/alpha/src/other_tests.rs";
const PAIR: &str = "Rename other.rs to group.rs and other_tests.rs to group_tests.rs.";
const MISSING: &str = "missing-file-keeps-decision-open";
const TARGET: &str = "fn find_in_group() {\n    inspect_members();\n}\n";
const OTHER: &str = "fn other_group() {}\n";

#[derive(Debug)]
enum Change {
    Module,
    Split,
    Rename,
    Include,
    Removal,
}

#[test]
fn next_keeps_a_finding_open_when_its_file_disappears() -> TestResult<()> {
    check_changes(&[Change::Removal])
}

#[test]
fn next_keeps_a_finding_open_when_the_file_becomes_a_module_or_splits() -> TestResult<()> {
    check_changes(&[Change::Module, Change::Split])
}

#[test]
fn next_keeps_a_finding_open_when_code_moves_to_a_renamed_function_or_include() -> TestResult<()> {
    check_changes(&[Change::Rename, Change::Include])
}

fn check_changes(changes: &[Change]) -> TestResult<()> {
    for change in changes {
        check_change(change).map_err(|error| format!("{change:?}: {error}"))?;
    }
    Ok(())
}

fn check_change(change: &Change) -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-moved-finding-");
    let root = fixture.path();
    restore(root, "next/decision-waive-absent-sites")?;
    let directory = root.join("site-moved");
    let repo = directory.join("repo");
    let src = repo.join("crates/alpha/src");
    let original = format!("{TARGET}{OTHER}");
    fs::write(repo.join(PATH), &original)?;
    let judged = commit(&repo, "Read the declaration")?;
    fs::remove_file(repo.join(PATH))?;
    match change {
        Change::Module => {
            fs::create_dir(src.join("lib"))?;
            fs::write(src.join("lib/mod.rs"), original)?;
        },
        Change::Split => {
            fs::write(src.join("group.rs"), "fn find_in_group() {}\n")?;
            fs::write(src.join("other.rs"), OTHER)?;
        },
        Change::Rename => {
            fs::write(src.join("group.rs"), "fn locate() { inspect_members(); }\n")?;
        },
        Change::Include => {
            fs::write(src.join("group.inc"), TARGET)?;
            fs::write(src.join("other.rs"), "include!(\"group.inc\");\n")?;
        },
        Change::Removal => {},
    }
    let ledger = sync_change(&directory, "Remove the old path")?;
    ledger.execute("UPDATE tickets SET base = ?1, checkpoint = ?1", [judged])?;
    ledger.execute(
        "UPDATE held_findings SET anchor_commit = '', text = 'fn find_in_group in lib.rs'",
        [],
    )?;
    assert_wait_on_unchanged_ledger(
        root,
        &directory,
        &ledger,
        PATH,
        &format!("{PATH} is gone. Its code may have moved and needs a new reading."),
    )?;
    Ok(())
}

#[test]
fn a_filed_file_rename_waits_for_a_missing_source() -> TestResult<()> {
    const RENAME: &str = "Rename other.rs to group.rs.";
    check_missing_source(FILE, "nested/other.rs", RENAME)?;
    check_missing_source(FILE, "group.rs", RENAME)
}

#[test]
fn a_filed_file_rename_waits_for_a_missing_companion() -> TestResult<()> {
    check_missing_source(TESTS, "group_tests.rs", PAIR)
}

fn check_missing_source(missing: &str, destination: &str, instruction: &str) -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-missing-file-rename-");
    let root = fixture.path();
    restore(root, "next/follow-withdrawals")?;
    let directory = root.join(MISSING);
    let repo = directory.join("repo");
    fs::write(repo.join(TESTS), OTHER)?;
    let judged = commit(&repo, "Read the files before the rename")?;
    let src = repo.join("crates/alpha/src");
    fs::create_dir(src.join("nested"))?;
    fs::rename(repo.join(missing), src.join(destination))?;
    let ledger = sync_change(&directory, "Move one rename source")?;
    ledger.execute(
        "UPDATE tickets SET base = ?1, files = json_array(?2)",
        [judged.as_str(), FILE],
    )?;
    let filed = ledger.execute(
        "UPDATE held_findings SET path=?1, anchor_commit=?2, kind='rename',
             before='other.rs', after=?3 WHERE state='filed'",
        [FILE, &judged, instruction],
    )?;
    assert_eq!(filed, 1);
    let reply = assert_wait_on_unchanged_ledger(
        root,
        &directory,
        &ledger,
        FILE,
        &format!("{missing} is gone. Its code may have moved and needs a new reading."),
    )?;
    let effects = reply["effects"].as_array().ok_or("missing effects")?;
    assert!(effects.iter().all(|effect| effect["kind"] != "renumber"));
    let notes = reply["notes"].as_array().ok_or("missing notes")?;
    assert!(notes.iter().all(|note| note["kind"] != "follow"));
    Ok(())
}

#[test]
fn a_missing_companion_prevents_a_waiver_after_the_ticket_drops() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-dropped-rename-");
    let root = fixture.path();
    restore(root, "next/site-after-queue-drop")?;
    let directory = root.join("site-after-queue-drop");
    let repo = directory.join("repo");
    fs::write(repo.join(TESTS), OTHER)?;
    let judged = commit(&repo, "Read the rename and its companion")?;
    fs::remove_file(repo.join(TESTS))?;
    fs::write(repo.join(FILE), "pub struct Parent {\n    new: u32,\n}\n")?;
    let ledger = sync_change(&directory, "Change the field and remove the companion")?;
    git(&repo, &["update-ref", "refs/heads/style-unit", "HEAD"])?;
    let fingerprint = git(&repo, &["rev-parse", &format!("HEAD:{FILE}")])?;
    ledger.execute("UPDATE tickets SET files=json_array(?1)", [FILE])?;
    ledger.execute("UPDATE tickets SET base=?1 WHERE id='1'", [&judged])?;
    let filed = ledger.execute(
        "UPDATE held_findings SET path=?1, anchor_commit=?2, kind='rename', before='other.rs',
         after=?3 WHERE build_ticket='7' AND state='filed'",
        [FILE, &judged, PAIR],
    )?;
    assert_eq!(filed, 1);
    // Judgment 2 has the original fingerprint. Keep higher rank coverage current.
    let judgments = ledger.execute(
        r#"INSERT INTO judgments(rule,rule_blob,input_scope,input_fingerprint,path,"commit",
                verdict,verdict_detail,ticket,worker,recorded_at)
           SELECT h.rule,h.rule_blob,'file',j.input_fingerprint,h.path,h.anchor_commit,
                  'held','',h.ticket,'fixture',h.created_at
           FROM held_findings h JOIN judgments j ON j.path=h.path WHERE j.id=2
           UNION ALL
           SELECT rule,rule_blob,'file',?1,path,(SELECT tip FROM sync),
                  'clean','','','fixture','2099-01-01T00:00:00+00:00' FROM held_findings"#,
        [&fingerprint],
    )?;
    assert_eq!(judgments, 2);
    ledger.execute(
        r#"UPDATE judgments SET "commit"=(SELECT tip FROM sync), input_fingerprint=?1 WHERE id=2"#,
        [&fingerprint],
    )?;
    let reply = assert_wait_on_unchanged_ledger(
        root,
        &directory,
        &ledger,
        FILE,
        &format!("{TESTS} is gone. Its code may have moved and needs a new reading."),
    )?;
    assert_eq!(
        reply["notes"][0]["outcome"]["declaration"],
        json!({"status":"kept_for_open_build","ticket":"7"})
    );
    assert_eq!(reply["effects"][0]["kind"], "ticket_drop");
    assert_eq!(reply["effects"][0]["ticket"], "7");
    Ok(())
}

#[test]
fn a_filed_finding_waits_when_the_struct_is_gone() -> TestResult<()> {
    // The function keeps the name in the crate, but no struct remains.
    check_missing_struct("fn Parent() {}\n")
}

#[test]
fn a_filed_finding_waits_when_its_field_moves_to_an_existing_struct() -> TestResult<()> {
    check_missing_struct("pub struct Parent {\n    old: u32,\n}\n")
}

fn check_missing_struct(destination: &str) -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-missing-struct-");
    let root = fixture.path();
    restore(root, "next/follow-withdrawals")?;
    let directory = root.join(MISSING);
    let repo = directory.join("repo");
    let other = repo.join("crates/alpha/src/other.rs");
    fs::copy(&other, repo.join(PATH))?;
    fs::write(&other, "pub struct Parent {}\n")?;
    let judged = commit(&repo, "Read the field in lib.rs")?;
    fs::remove_file(repo.join(PATH))?;
    fs::write(&other, destination)?;
    let ledger = sync_change(&directory, "Remove lib.rs")?;
    ledger.execute("UPDATE tickets SET base = ?1", [&judged])?;
    ledger.execute("UPDATE held_findings SET anchor_commit = ?1", [judged])?;
    let reply = assert_wait_on_unchanged_ledger(
        root,
        &directory,
        &ledger,
        PATH,
        &format!("{PATH} is gone. Its code may have moved and needs a new reading."),
    )?;
    let notes = &reply["notes"];
    assert_eq!(notes[0]["kind"], "follow");
    assert_eq!(
        notes[0]["outcome"]["declaration"]["status"],
        "declaration_gone_from_file"
    );
    Ok(())
}

#[test]
fn an_unfiled_finding_is_withdrawn_when_its_file_is_gone() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-unfiled-removal-");
    let root = fixture.path();
    restore(root, "next/follow-withdrawals")?;
    let directory = root.join(MISSING);
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    ledger.execute(
        "UPDATE held_findings SET state = 'unfiled', proposal = ''",
        [],
    )?;
    let id: String =
        ledger.query_row("SELECT finding_id FROM held_findings", [], |row| row.get(0))?;
    let tip: String = ledger.query_row("SELECT tip FROM sync", [], |row| row.get(0))?;
    let rules = directory.join("rules.json");
    fs::write(&rules, r#"{"rules":{}}"#)?;
    let request = json!({"operation":"follow","tip":tip,"ids":[id],"rules":rules});
    let plan = ticket(&directory, "checkpoint", &request)?;
    assert_eq!(
        plan["findings"][0]["declaration"]["status"],
        "declaration_removed"
    );
    assert_eq!(plan["removals"], json!([id]));
    let change = json!({
        "revision": plan["observed"]["ledger_revision"]["revision"],
        "recorded_at": "now", "tip": tip, "moves": plan["moves"],
        "renames": plan["renames"], "removals": plan["removals"]
    });
    ticket(&directory, "follow", &change)?;
    let withdrawn: bool = ledger.query_row(
        "SELECT state = 'withdrawn' AND declaration_gone_at = ?1 FROM held_findings",
        [tip],
        |row| row.get(0),
    )?;
    assert!(withdrawn);
    Ok(())
}

fn ticket(directory: &Path, action: &str, request: &Value) -> TestResult<Value> {
    let output = support::output_with_input(
        Command::new(env!("CARGO_BIN_EXE_cargo-style"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["ticket", action, "--repo"])
            .arg(directory.join("repo"))
            .arg("--ledger")
            .arg(directory.join("ledger.sqlite")),
        &serde_json::to_vec(request)?,
    )?;
    if !output.status.success() {
        return Err(String::from_utf8(output.stderr)?.into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn a_recorded_withdrawal_closes_the_decision_and_renumbers() -> TestResult<()> {
    check_recorded_withdrawal(MISSING)
}

#[test]
fn a_recorded_withdrawal_refreshes_the_decision_and_keeps_the_other_finding() -> TestResult<()> {
    check_recorded_withdrawal("missing-file-allows-other-finding")
}

fn check_recorded_withdrawal(case: &str) -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-recorded-withdrawal-");
    let root = fixture.path();
    restore(root, "next/follow-withdrawals")?;
    let directory = root.join(case);
    let issue = directory.join("proposals/decision.md");
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    let withdrawn = ledger.execute(
        "UPDATE held_findings SET state='withdrawn', declaration_gone_at=(SELECT tip FROM sync),
         updated_at='2100-01-01T00:00:00.000000+00:00' WHERE path=?1",
        [PATH],
    )?;
    assert_eq!(withdrawn, 1);
    let mut expected = Vec::new();
    let proposal = if case == MISSING {
        // The follow step needs a filed finding. Give it a separate decision.
        let other = issue.with_file_name("other.md");
        fs::copy(&issue, &other)?;
        ledger.execute(
            "INSERT INTO held_findings (finding_id,rule,path,line,text,kind,before,after,
                 rule_blob,ticket,state,proposal,created_at,updated_at,anchor_commit)
             SELECT '2fa0f17c1be2e13d',rule,'crates/alpha/src/other.rs',line,text,kind,before,
                 after,rule_blob,ticket,'filed',?1,created_at,created_at,anchor_commit
             FROM held_findings WHERE path=?2",
            [other.to_str().ok_or("invalid decision path")?, PATH],
        )?;
        let reason =
            "nothing left to build: withdrawn: 5439809667f674c8 (declaration gone at eafbae4)";
        expected.push(json!({"kind":"close","issue":issue,"reason":reason}));
        expected.push(json!({"kind":"renumber"}));
        other
    } else {
        expected.push(json!({"kind":"refresh","issue":issue,"parent":"fixture parent"}));
        issue
    };
    let unit = "519c25c8-ef68-5f96-9d3b-e397387e64cd";
    let rule = "local:docs/style/names.md";
    let pin = "67a13f64a58d93d70a208fb9aec299943ca7c9dc";
    let findings = ["2fa0f17c1be2e13d"];
    expected.extend([
        json!({"kind":"advance_ticket_counter","value":2}),
        json!({"kind":"ticket_add","row":{
            "id":"2","unit":unit,"kind":"proposal","family":"names","crate":"crates/alpha",
            "files":["crates/alpha/src/other.rs"],"finding_ids":findings,
            "proposal":proposal,"proposals":[proposal],"cells":[],"sites":[],
            "rule":"","rules":[rule],"rule_blobs":{(rule):pin}
        }}),
        json!({"kind":"ticket_assign","ticket":"2","branch":"refs/heads/style-unit"}),
        json!({"kind":"start","issue":proposal}),
        json!({"kind":"clear_sync_wait","unit":unit}),
    ]);
    let state = tempfile::tempdir_in(root)?;
    let reply = next(root, &directory, unit, state.path())?;
    assert_eq!(reply["effects"], Value::Array(expected));
    assert_eq!(reply["status"], "selected");
    let ticket = &reply["ticket"];
    assert_eq!(ticket["kind"], "proposal");
    assert_eq!(ticket["proposal"], json!(proposal));
    assert_eq!(ticket["finding_ids"], json!(findings));
    Ok(())
}

#[test]
fn a_clean_judgment_of_the_old_file_cannot_waive_a_move_to_two_files() -> TestResult<()> {
    check_two_destinations("stays_here!(2);\n")
}

#[test]
fn a_comment_in_the_old_file_cannot_hide_a_move_to_two_files() -> TestResult<()> {
    check_two_destinations("// moved_away!(1);\nstays_here!(2);\n")
}

fn check_two_destinations(old_file: &str) -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-two-destinations-");
    let root = fixture.path();
    restore(root, "next/waiver-releases-rank")?;
    let directory = root.join("waiver-releases-rank");
    let repo = directory.join("repo");
    let src = repo.join("crates/alpha/src");
    fs::write(repo.join(PATH), old_file)?;
    fs::copy(src.join("other.rs"), src.join("third.rs"))?;
    let ledger = sync_change(&directory, "Copy the moved line to a second file")?;
    let fingerprint = git(&repo, &["rev-parse", &format!("HEAD:{PATH}")])?;
    let judgment = ledger.execute(
        r#"UPDATE judgments SET "commit" = (SELECT tip FROM sync), input_fingerprint = ?1
           WHERE id = 4 AND verdict = 'clean' AND path = ?2"#,
        [fingerprint.as_str(), PATH],
    )?;
    assert_eq!(judgment, 1);
    ledger.execute("UPDATE held_findings SET text = 'moved_away!(1);'", [])?;
    assert_wait_on_unchanged_ledger(
        root,
        &directory,
        &ledger,
        PATH,
        "Code from crates/alpha/src/lib.rs moved to crates/alpha/src/other.rs or \
         crates/alpha/src/third.rs. It needs a new reading.",
    )?;
    Ok(())
}

fn restore(root: &Path, group: &str) -> TestResult<()> {
    let restored = support::restore(root, group)?;
    assert!(
        restored.status.success(),
        "{group}: {}",
        String::from_utf8_lossy(&restored.stderr)
    );
    Ok(())
}

fn sync_change(directory: &Path, message: &str) -> TestResult<Connection> {
    let repo = directory.join("repo");
    let tip = commit(&repo, message)?;
    for branch in ["main", "style/main"] {
        git(
            &repo,
            &["update-ref", &format!("refs/heads/{branch}"), &tip],
        )?;
    }
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    ledger.execute("UPDATE sync SET tip = ?1", [&tip])?;
    Ok(ledger)
}

fn assert_wait_on_unchanged_ledger(
    root: &Path,
    directory: &Path,
    ledger: &Connection,
    path: &str,
    reason: &str,
) -> TestResult<Value> {
    let unit: String = ledger.query_row("SELECT unit FROM tickets", [], |row| row.get(0))?;
    let state = tempfile::tempdir_in(root)?;
    let first = next(root, directory, &unit, state.path())?;
    let repeated = next(root, directory, &unit, state.path())?;
    assert_eq!(first["notes"], repeated["notes"]);
    assert_eq!(first["effects"], repeated["effects"]);
    let effects = first["effects"].as_array().ok_or("missing effects")?;
    let notes = first["notes"].as_array().ok_or("missing notes")?;
    assert!(
        effects.iter().all(|effect| !matches!(
            effect["kind"].as_str(),
            Some("waive" | "follow_declarations" | "close")
        )),
        "{first}"
    );
    let mut waits = notes.iter().filter(|note| note["kind"] == "finding_wait");
    let wait = waits.next().ok_or("missing finding_wait")?;
    assert_eq!(wait["path"], path);
    assert_eq!(wait["reason"], reason);
    assert_eq!(wait["count"], 1);
    assert!(waits.next().is_none(), "{first}");
    Ok(first)
}

fn commit(repo: &Path, message: &str) -> TestResult<String> {
    git(repo, &["add", "-A", "--", "crates/alpha/src"])?;
    git(repo, &["commit", "-m", message])?;
    git(repo, &["rev-parse", "HEAD"])
}

fn git(repo: &Path, arguments: &[&str]) -> TestResult<String> {
    let output = test_process::output(
        test_process::git_command()
            .current_dir(repo)
            .args(arguments),
    )?;
    if !output.status.success() {
        return Err(String::from_utf8(output.stderr)?.into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn next(root: &Path, directory: &Path, unit: &str, state: &Path) -> TestResult<Value> {
    let output = test_process::output(
        Command::new(env!("CARGO_BIN_EXE_cargo-style"))
            .current_dir(directory)
            .env("PATH", search::path()?)
            .env("HOME", root.join("home"))
            .env("CONF_DIR", root.join("home/.claude/config"))
            .env("TMPDIR", root.join("temp"))
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("SHOWRUNNER_STATE_DIR", directory.join("showrunners"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("STAFF_FILE", root.join("staff.json"))
            .env(support::STATE_DIRECTORY, state)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["next", "--repo"])
            .arg(directory.join("repo"))
            .arg("--ledger")
            .arg(directory.join("ledger.sqlite"))
            .args(["--unit", unit, "--state"])
            .arg(directory.join("state.json")),
    )?;
    if !output.status.success() {
        return Err(String::from_utf8(output.stderr)?.into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn next_reports_four_rename_waits_after_the_first_merge() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-renames-");
    let root = fixture.path();
    restore(root, "next/follow-withdrawals")?;
    let directory = root.join(MISSING);
    let repo = directory.join("repo");
    let origin = "https://github.com/example/alpha";
    git(&repo, &["remote", "add", "origin", origin])?;
    let source = "fn measure() {\n    let height = 1;\n    let width = 2;\n}\n";
    fs::write(repo.join(PATH), source)?;
    fs::write(repo.join(FILE), OTHER)?;
    fs::write(repo.join(TESTS), "fn check_group() {}\n")?;
    let judged = commit(&repo, "Read the original declarations")?;
    fs::write(repo.join(PATH), source.replace("height", "size"))?;
    fs::rename(repo.join(FILE), repo.join("crates/alpha/src/group.rs"))?;
    let ledger = sync_change(&directory, "Rename height and move other.rs")?;
    git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"])?;
    ledger.execute(
        "UPDATE tickets SET base=?1, files=json_array(?2,?3,?4)",
        [judged.as_str(), PATH, FILE, TESTS],
    )?;
    let width = "5439809667f674c8";
    let height = "1111111111111111";
    let destination = "2222222222222222";
    let companion = "3333333333333333";
    ledger.execute(
        "UPDATE held_findings SET anchor_commit=?1, kind='rename', line=3,
         text='let width = 2;', before='width', after='size' WHERE finding_id=?2",
        [&judged, width],
    )?;
    let shared = "Rename other_tests.rs to group.rs.";
    let pair = "Rename other_tests.rs to checks.rs and other.rs to detail.rs.";
    let check = "fn check_group() {}";
    for (id, path, line, text, before, after) in [
        (height, PATH, 2, "let height = 1;", "height", "pixels"),
        (destination, TESTS, 1, check, "other_tests.rs", shared),
        (companion, TESTS, 1, check, "other_tests.rs", pair),
    ] {
        let inserted = ledger.execute(
            "INSERT INTO held_findings(finding_id,rule,path,line,text,kind,before,after,
                 rule_blob,ticket,state,proposal,created_at,updated_at,anchor_commit)
             SELECT ?1,rule,?2,?3,?4,kind,?5,?6,rule_blob,ticket,state,proposal,created_at,
                    updated_at,anchor_commit FROM held_findings WHERE finding_id=?7",
            rusqlite::params![id, path, line, text, before, after, width],
        )?;
        assert_eq!(inserted, 1);
    }
    let unit: String = ledger.query_row("SELECT unit FROM tickets", [], |row| row.get(0))?;
    let state = tempfile::tempdir_in(root)?;
    let reply = next(root, &directory, &unit, state.path())?;
    let notes = reply["notes"].as_array().ok_or("missing notes")?;
    let waits = notes
        .iter()
        .filter(|note| note["kind"] == "finding_wait")
        .collect::<Vec<_>>();
    assert_eq!(waits.len(), 4, "{reply}");
    let group = "crates/alpha/src/group.rs";
    for (path, reason) in [
        (PATH, format!("size is already in use. Read {width} again.")),
        (PATH, format!("Cannot find height. Read {height} again.")),
        (
            TESTS,
            format!(
                "rename path {group} already exists. Read {destination} again, unless an approved rename moves it away."
            ),
        ),
        (
            TESTS,
            format!("{FILE} is gone. Its code may have moved and needs a new reading."),
        ),
    ] {
        assert!(
            waits
                .iter()
                .any(|note| note["path"] == path && note["reason"] == reason && note["count"] == 1),
            "{reply}"
        );
    }
    Ok(())
}

#[test]
fn next_withholds_a_queued_ticket_when_its_open_proposal_loses_approval() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-approval-");
    let root = fixture.path();
    restore(root, "next/queued-proposal-drops-extras")?;
    let directory = root.join("queued-proposal-drops-extras");
    let unit = "519c25c8-ef68-5f96-9d3b-e397387e64cd";
    let select = || {
        let state = tempfile::tempdir_in(root)?;
        next(root, &directory, unit, state.path())
    };
    let assigns_seven = |reply: &Value| {
        reply["effects"].as_array().is_some_and(|effects| {
            effects
                .iter()
                .any(|effect| effect["kind"] == "ticket_assign" && effect["ticket"] == "7")
        })
    };
    let approved = select()?;
    assert_eq!(approved["ticket"]["id"], "7", "{approved}");
    assert!(assigns_seven(&approved), "{approved}");

    let proposal = directory.join("proposals/decision.md");
    let saved = fs::read_to_string(&proposal)?;
    let pending = saved.replacen(&format!("\nunit: {unit}\n"), "\n", 1);
    assert_ne!(pending, saved);
    fs::write(proposal, pending)?;
    let unapproved = select()?;
    assert_ne!(unapproved["ticket"]["id"], "7", "{unapproved}");
    assert!(!assigns_seven(&unapproved), "{unapproved}");
    Ok(())
}

#[test]
fn next_drops_the_whole_ticket_when_either_decision_loses_approval() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-two-decisions-");
    let root = fixture.path();
    restore(root, "next/phase-proposal")?;
    let directory = root.join("phase-proposal-cells");
    let unit = "519c25c8-ef68-5f96-9d3b-e397387e64cd";
    let first = directory.join("proposals/decision.md");
    let second = directory.join("proposals/listed.md");
    let primary = ["5978a30219723fc3", "2d5dac7ebcffe03f", "1ea79f21fc74ffee"];
    for (proposal, findings) in [
        (second.as_path(), &["cee9c572f3be1526"][..]),
        (first.as_path(), primary.as_slice()),
    ] {
        if proposal == first.as_path() {
            // Make both decisions require a direct read outside the store scan.
            let path = directory.join("state.json");
            let mut inputs: Value = serde_json::from_slice(&fs::read(&path)?)?;
            inputs["proposals_folder"] = json!("");
            fs::write(path, serde_json::to_vec(&inputs)?)?;
        }
        let saved = fs::read_to_string(proposal)?;
        let pending = saved.replacen(&format!("\nunit: {unit}\n"), "\n", 1);
        assert_ne!(pending, saved);
        fs::write(proposal, pending)?;
        let state = tempfile::tempdir_in(root)?;
        let reply = next(root, &directory, unit, state.path())?;
        fs::write(proposal, saved)?;
        let effects = reply["effects"].as_array().ok_or("missing effects")?;
        assert_eq!(reply["effects"][0]["kind"], "ticket_drop", "{reply}");
        assert_eq!(reply["effects"][0]["ticket"], "7");
        assert_ne!(reply["ticket"]["id"], "7");
        let holds = |ticket: &Value| {
            ticket["finding_ids"].as_array().is_some_and(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .any(|id| findings.contains(&id))
            })
        };
        assert!(!holds(&reply["ticket"]), "{reply}");
        assert!(
            effects.iter().all(|effect| match effect["kind"].as_str() {
                Some("ticket_assign") => effect["ticket"] != "7",
                Some("ticket_add") => !holds(&effect["row"]),
                Some("start") => effect["issue"] != json!(proposal),
                Some("waive" | "follow_declarations" | "close") => false,
                _ => true,
            }),
            "{reply}"
        );
        if proposal == first.as_path() {
            let reads = reply["decisions_read"].as_array().ok_or("missing reads")?;
            for path in [&first, &second] {
                assert!(
                    reads
                        .iter()
                        .any(|read| read["path"] == json!(path) && read["source"] == "direct"),
                    "{reply}"
                );
            }
        }
    }
    Ok(())
}

fn check_hold(reply: &Value, missing: &Path, findings: &[&str]) -> TestResult<()> {
    assert_ne!(reply["ticket"]["id"], "7", "{reply}");
    let notes = reply["notes"].as_array().ok_or("missing notes")?;
    let mut waits = notes
        .iter()
        .filter(|note| note["kind"] == "assignment_wait" && note["ticket"] == "7");
    let wait = waits.next().ok_or("missing hold")?;
    assert_eq!(
        wait["reason"],
        format!("decision record missing: {}", missing.display())
    );
    assert!(waits.next().is_none(), "{reply}");
    for effect in reply["effects"].as_array().ok_or("missing effects")? {
        assert_ne!(effect["ticket"], "7", "{reply}");
        assert_ne!(effect["issue"], json!(missing), "{reply}");
        for ids in [&effect["finding_ids"], &effect["row"]["finding_ids"]] {
            assert!(
                !ids.as_array().is_some_and(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .any(|id| findings.contains(&id))
                }),
                "{reply}"
            );
        }
    }
    Ok(())
}

#[test]
fn next_holds_only_the_ticket_with_a_missing_decision() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-missing-decision-");
    let root = fixture.path();
    restore(root, "next/phase-proposal")?;
    let directory = root.join("phase-proposal-cells");
    let unit = "519c25c8-ef68-5f96-9d3b-e397387e64cd";
    let first = directory.join("proposals/decision.md");
    let second = directory.join("proposals/listed.md");
    let saved = fs::read_to_string(&first)?;
    let pending = saved.replacen(&format!("\nunit: {unit}\n"), "\n", 1);
    assert_ne!(pending, saved);
    fs::write(&first, pending)?;
    fs::rename(&second, root.join("listed.md"))?;
    let path = directory.join("state.json");
    let inputs = fs::read(&path)?;
    let state = tempfile::tempdir_in(root)?;
    let select = || next(root, &directory, unit, state.path());
    let findings = [
        "5978a30219723fc3",
        "1ea79f21fc74ffee",
        "cee9c572f3be1526",
        "2d5dac7ebcffe03f",
    ];
    let check_pending = || -> TestResult<()> {
        let reply = select()?;
        check_hold(&reply, &second, &findings)?;
        let effects = reply["effects"].as_array().ok_or("missing effects")?;
        assert!(
            effects.iter().all(|effect| effect["issue"] != json!(first)),
            "{reply}"
        );
        Ok(())
    };
    check_pending()?;
    let mut outside: Value = serde_json::from_slice(&inputs)?;
    outside["family_pilot_scopes"]["names"] = json!({"kind":"crates","crates":[]});
    fs::write(&path, serde_json::to_vec(&outside)?)?;
    check_pending()?;
    fs::write(&path, inputs)?;

    // Ticket 8 builds another finding of the first decision.
    fs::write(&first, saved)?;
    let mut ledger = Connection::open(directory.join("ledger.sqlite"))?;
    ledger.execute_batch("PRAGMA synchronous=OFF")?;
    let transaction = ledger.transaction()?;
    let (&shared, held) = findings.split_last().ok_or("missing shared finding")?;
    transaction.execute(
        "UPDATE tickets SET finding_ids=?1,
             files=json_array('crates/alpha/src/keep.rs','crates/alpha/src/third.rs')
         WHERE id='7'",
        [serde_json::to_string(held)?],
    )?;
    transaction.execute(
        "INSERT INTO tickets (id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,
                              state,branch,checkpoint,created_at,updated_at,proposal,finding_ids)
         SELECT '8',t.unit,'proposal',t.family,t.rule,t.crate,json_array(h.path),'[]',
                t.rules,t.rule_blobs,'queued','','',t.created_at,t.updated_at,
                h.proposal,json_array(h.finding_id)
         FROM held_findings h JOIN tickets t ON t.id=h.ticket WHERE h.finding_id=?1",
        [shared],
    )?;
    transaction.execute(
        "UPDATE held_findings SET build_ticket='8' WHERE finding_id=?1",
        [shared],
    )?;
    transaction.commit()?;
    let reply = select()?;
    check_hold(&reply, &second, held)?;
    assert_eq!(reply["ticket"]["id"], "8", "{reply}");
    assert_eq!(reply["ticket"]["finding_ids"], json!([shared]));
    let effects = reply["effects"].as_array().ok_or("missing effects")?;
    assert!(
        effects
            .iter()
            .any(|effect| effect["kind"] == "ticket_assign" && effect["ticket"] == "8"),
        "{reply}"
    );
    let mut shared_effects = effects
        .iter()
        .filter(|effect| effect["issue"] == json!(first));
    assert_eq!(
        shared_effects.next().ok_or("missing start")?["kind"],
        "start"
    );
    assert!(shared_effects.next().is_none(), "{reply}");
    Ok(())
}

#[test]
fn next_follows_only_the_other_rename_when_a_queued_decision_is_absent() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-awaiting-approval-");
    let root = fixture.path();
    restore(root, "next/follow-unapproved-rename")?;
    let directory = root.join("rename-awaiting-approval");
    let decision = directory.join("proposals/decision.md");
    fs::rename(&decision, root.join("decision.md"))?;
    let state = tempfile::tempdir_in(root)?;
    let unit = "519c25c8-ef68-5f96-9d3b-e397387e64cd";
    let reply = next(root, &directory, unit, state.path())?;
    let follow = &reply["effects"][0];
    assert_eq!(follow["kind"], "follow_declarations", "{reply}");
    assert_eq!(follow["finding_ids"], json!(["2fa0f17c1be2e13d"]));
    assert_eq!(
        follow["outcomes"]
            .as_array()
            .ok_or("missing outcomes")?
            .len(),
        1
    );
    assert_eq!(follow["outcomes"][0]["finding_id"], "2fa0f17c1be2e13d");
    check_hold(&reply, &decision, &["759b4cb4ed773f6b"])
}
