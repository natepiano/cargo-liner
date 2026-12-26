//! Compare the original-site reply with strict proof from the Python ledger.

#[path = "support/anchored_renames.rs"]
mod anchored_renames;
#[path = "../src/source_sites/tests/continuations.rs"]
mod continuations;
#[path = "support/ledger_revision.rs"]
mod ledger_revision;
#[path = "support/parity.rs"]
mod support;

use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use ledger_revision::observed_revision;
use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use support::TestResult;

const BUILD_CASE: &str = "unchanged crate inputs with build history";

#[derive(Deserialize)]
struct SiteCase {
    name:   String,
    answer: Value,
}

#[derive(Deserialize)]
struct FailedSiteRequest {
    name:       String,
    ledger:     String,
    finding:    String,
    diagnostic: String,
}

#[derive(Deserialize)]
struct FindingAtAlternateTip {
    ledger:     String,
    synced_tip: String,
    site:       SiteCase,
}

#[derive(Deserialize)]
struct OracleAnswers {
    synced_tip:          String,
    missing_pin:         String,
    missing_rule:        String,
    missing_pin_finding: String,
    cases:               Vec<SiteCase>,
    failures:            Vec<FailedSiteRequest>,
    non_utf8_ignore:     FindingAtAlternateTip,
}

#[test]
fn original_site_matches_python_in_request_order() -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-original-site-");
    let root = directory.path();
    let oracle = original_site_answers(root)?;
    let ledger = root.join("ledger.sqlite");
    let before = std::fs::read(&ledger)?;

    assert_site_reply(root, &oracle)?;
    assert_site_reply_with_policy(root, &oracle)?;
    assert_finding_at_alternate_tip(root, &oracle.non_utf8_ignore)?;
    assert_missing_pin_error(root, &oracle)?;
    for failure in &oracle.failures {
        assert_request_error(root, failure)?;
    }
    assert_eq!(std::fs::read(ledger)?, before, "the ledger bytes changed");
    Ok(())
}

fn original_site_answers(root: &Path) -> TestResult<OracleAnswers> {
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let output = support::restore(root, "oracle/original_site")?;
    assert!(
        output.status.success(),
        "Python site oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn finding(root: &Path, rules: &str, ids: &[&str]) -> TestResult<Output> {
    finding_in_ledger(root, "ledger.sqlite", rules, ids)
}

fn finding_in_ledger(root: &Path, ledger: &str, rules: &str, ids: &[&str]) -> TestResult<Output> {
    support::output_with_input(finding_command(root, ledger, rules).args(ids), &[])
}

fn finding_command(root: &Path, ledger: &str, rules: &str) -> FixtureCommand {
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .env("HOME", root.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("finding")
        .arg("--repo")
        .arg(root.join("repo"))
        .arg("--ledger")
        .arg(root.join(ledger))
        .arg("--rules")
        .arg(root.join(rules));
    command
}

fn assert_site_reply(root: &Path, oracle: &OracleAnswers) -> TestResult<()> {
    let ids = oracle
        .cases
        .iter()
        .map(|case| {
            case.answer["id"]
                .as_str()
                .ok_or("missing oracle finding id")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut reply = site_reply(root, &finding(root, "rules.json", &ids)?, oracle)?;
    let findings = reply["findings"]
        .as_array_mut()
        .ok_or("missing finding replies")?;
    assert_eq!(findings.len(), ids.len());
    for (actual, expected) in findings.iter_mut().zip(&oracle.cases) {
        if matches!(
            expected.name.as_str(),
            "unchanged crate inputs" | BUILD_CASE
        ) {
            let refusal = json!({
                "status": "unproved",
                "reason": "rename admission requires --rename-policy <rename_policy.toml>",
                "line": 0,
                "text": ""
            });
            assert_eq!(actual["rename_admission"], refusal, "{}", expected.name);
            if expected.name == BUILD_CASE {
                assert_eq!(actual["rename_applied"], refusal, "{}", expected.name);
            }
        }
        assert_site_fields(actual, expected)?;
    }
    Ok(())
}

fn assert_site_reply_with_policy(root: &Path, oracle: &OracleAnswers) -> TestResult<()> {
    let expected = oracle
        .cases
        .iter()
        .find(|case| case.name == BUILD_CASE)
        .ok_or("missing build case")?;
    let id = expected.answer["id"]
        .as_str()
        .ok_or("missing build finding id")?;
    let policy = root.join("rename_policy.toml");
    std::fs::write(&policy, b"inert_attributes = []\nstd_macros = []\n")?;
    let output = support::output_with_input(
        finding_command(root, "ledger.sqlite", "rules.json")
            .arg("--rename-policy")
            .arg(policy)
            .arg(id),
        &[],
    )?;
    let mut reply = site_reply(root, &output, oracle)?;
    let actual = &mut reply["findings"][0];
    assert_eq!(actual["rename_admission"]["status"], "admitted");
    assert_eq!(actual["rename_applied"]["status"], "not_applied");
    assert_site_fields(actual, expected)
}

fn assert_finding_at_alternate_tip(
    root: &Path,
    expected: &FindingAtAlternateTip,
) -> TestResult<()> {
    let id = expected.site.answer["id"]
        .as_str()
        .ok_or("missing oracle finding id")?;
    let ledger = root.join(&expected.ledger);
    let before = std::fs::read(&ledger)?;
    let output = finding_in_ledger(root, &expected.ledger, "rules.json", &[id])?;
    let mut reply = site_reply_at(&output, &expected.synced_tip, &ledger)?;
    assert_site_fields(&mut reply["findings"][0], &expected.site)?;
    assert_eq!(std::fs::read(ledger)?, before, "the ledger bytes changed");
    Ok(())
}

fn site_reply(root: &Path, output: &Output, oracle: &OracleAnswers) -> TestResult<Value> {
    site_reply_at(output, &oracle.synced_tip, &root.join("ledger.sqlite"))
}

fn site_reply_at(output: &Output, synced_tip: &str, ledger: &Path) -> TestResult<Value> {
    assert!(
        output.status.success(),
        "The finding request did not return original_site: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr.as_slice(), b"");
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reply["schema"], 7);
    assert_eq!(
        reply["observed"],
        json!({"synced_tip":synced_tip, "ledger_revision":observed_revision(ledger)?})
    );
    Ok(reply)
}

fn assert_site_fields(actual: &mut Value, expected: &SiteCase) -> TestResult<()> {
    if expected.answer["status"] != "unknown_finding" {
        let fields = actual.as_object_mut().ok_or("expected a finding object")?;
        for field in [
            "same_declaration",
            "outside_rename",
            "rename_admission",
            "rename_applied",
            "footprint",
            "declaration",
            "site_evidence",
            "approvals",
        ] {
            let _ = fields
                .remove(field)
                .ok_or_else(|| format!("{}: missing {field}", expected.name))?;
        }
    }
    assert_eq!(&*actual, &expected.answer, "{}", expected.name);
    Ok(())
}

fn assert_missing_pin_error(root: &Path, oracle: &OracleAnswers) -> TestResult<()> {
    let output = finding(
        root,
        "missing-rule-blob.json",
        &[&oracle.missing_pin_finding],
    )?;
    assert!(!output.status.success(), "the missing pin gave a reply");
    assert_eq!(output.stdout.as_slice(), b"");
    let diagnostic = String::from_utf8(output.stderr)?;
    assert_eq!(diagnostic.lines().count(), 1, "{diagnostic}");
    assert!(diagnostic.contains(&oracle.missing_rule), "{diagnostic}");
    assert!(diagnostic.contains(&oracle.missing_pin), "{diagnostic}");
    Ok(())
}

fn assert_request_error(root: &Path, failure: &FailedSiteRequest) -> TestResult<()> {
    let ledger = root.join(&failure.ledger);
    let before = std::fs::read(&ledger)?;
    let output = finding_in_ledger(root, &failure.ledger, "rules.json", &[&failure.finding])?;
    assert!(!output.status.success(), "{} gave a reply", failure.name);
    assert_eq!(output.stdout.as_slice(), b"", "{}", failure.name);
    let diagnostic = String::from_utf8(output.stderr)?;
    assert_eq!(
        diagnostic.lines().count(),
        1,
        "{}: {diagnostic}",
        failure.name
    );
    assert!(
        diagnostic.contains(&failure.diagnostic),
        "{}: {diagnostic}",
        failure.name
    );
    assert_eq!(
        std::fs::read(ledger)?,
        before,
        "{} changed the ledger",
        failure.name
    );
    Ok(())
}

fn commit_owner(repo: &Path, parent: &str, path: &str, source: &str) -> TestResult<String> {
    commit_sources(repo, parent, [(path, source)])
}

fn commit_sources<'a>(
    repo: &Path,
    parent: &str,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> TestResult<String> {
    let repository = gix::open(repo)?;
    let parent = repository.find_commit(gix::ObjectId::from_hex(parent.as_bytes())?)?;
    let mut commit = parent.decode()?.into_owned()?;
    let mut tree = repository.edit_tree(commit.tree)?;
    for (path, source) in files {
        tree.upsert(
            path,
            gix::objs::tree::EntryKind::Blob,
            repository.write_blob(source)?,
        )?;
    }
    commit.tree = tree.write()?.detach();
    commit.parents.clear();
    commit.parents.push(parent.id);
    commit.message = "Owner\n".into();
    Ok(repository.write_object(commit)?.to_string())
}

fn assert_owner_move_refused(prefix: &str) -> TestResult<()> {
    let work = "        fn work() {\n            let old = 791;\n        }\n";
    let before = format!(
        "fn container() {{\n    {prefix} fn first() {{\n{work}    }}\n    {prefix} fn second() {{}}\n}}\n"
    );
    let after = format!(
        "fn container() {{\n    {prefix} fn first() {{}}\n    {prefix} fn second() {{\n{work}    }}\n}}\n"
    );
    check_sites(NAMES_CASE, &before, 4, &[(&after, None)])
}

const NAMES_CASE: &str = "line moves in the same names owner";
const TYPES_CASE: &str = "types keep an identical item";

fn check_sites(
    name: &str,
    before: &str,
    line: usize,
    revisions: &[(&str, Option<usize>)],
) -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-owner-move-");
    let root = directory.path();
    let repo = root.join("repo");
    let oracle = original_site_answers(root)?;
    let case = oracle
        .cases
        .iter()
        .find(|case| case.name == name)
        .ok_or("missing owner fixture")?;
    let id = case.answer["id"].as_str().ok_or("missing finding id")?;
    let path = case.answer["path"].as_str().ok_or("missing finding path")?;
    let judged = commit_owner(&repo, &oracle.synced_tip, path, before)?;
    let ledger = root.join("ledger.sqlite");
    let db = Connection::open(&ledger)?;
    let text = before.lines().nth(line - 1).ok_or("missing finding line")?;
    let finding_count = db.execute(
        "UPDATE held_findings SET line=?1, text=?2, anchor_commit=?3 WHERE finding_id=?4",
        params![i64::try_from(line)?, text, judged, id],
    )?;
    assert_eq!(finding_count, 1);
    if name == TYPES_CASE {
        let blob = gix::open(&repo)?.write_blob(before)?.to_string();
        let updated = db.execute(
            r#"UPDATE judgments SET "commit"=?1, input_fingerprint=?2
               WHERE ticket=(SELECT ticket FROM held_findings WHERE finding_id=?3)"#,
            params![judged, blob, id],
        )?;
        assert_eq!(updated, 1);
    }
    let mut tip = judged.clone();
    for &(after, expected) in revisions {
        tip = commit_owner(&repo, &tip, path, after)?;
        db.execute("UPDATE sync SET tip=?1", [&tip])?;
        let output = finding(root, "rules.json", &[id])?;
        let reply = site_reply_at(&output, &tip, &ledger)?;
        assert_owner(&reply["findings"][0], &judged, path, line, expected, after);
    }
    Ok(())
}

fn assert_owner(
    row: &Value,
    judged: &str,
    path: &str,
    line: usize,
    expected: Option<usize>,
    source: &str,
) {
    assert_eq!(row["status"], "anchored", "{source}: {row}");
    assert_eq!(row["commit"], judged, "{source}");
    for field in ["original_site", "site_evidence"] {
        if let Some(mapped) = expected {
            let site = json!({
                "status": "unchanged",
                "site": {"path": path, "line": mapped},
                "anchor": {"commit": judged, "path": path, "line": line}
            });
            assert_eq!(row[field], site, "{source} {row}");
        } else {
            assert_eq!(row[field]["status"], "needs_judgment", "{source} {row}");
        }
    }
}

fn assert_continuation(expression: &str) -> TestResult<()> {
    let source = format!("fn work() {{\n    {expression}\n    let old = 791;\n}}\n");
    let shifted = format!("fn sibling() {{}}\n{source}");
    let changed = source.replace(expression, &format!("{expression} changed();"));
    check_sites(
        TYPES_CASE,
        &source,
        3,
        &[(&shifted, Some(4)), (&changed, None)],
    )
}

#[test]
fn macro_opacity_stops_at_the_end_of_the_body() -> TestResult<()> {
    let source = "macro_rules! identity {\n    ($x:expr) => { $x };\n}\nfn work() {\n    let old = 791;\n}\n";
    let shifted = format!("// heading\n{source}");
    check_sites(NAMES_CASE, source, 5, &[(&shifted, Some(6))])
}

#[test]
fn macro_site_refuses_even_without_metavariables() -> TestResult<()> {
    let source = "macro_rules! declarations { () => {\n    fn work() {\n        let old = 791;\n    }\n}; }\n";
    let shifted = format!("// heading\n{source}");
    check_sites(NAMES_CASE, source, 3, &[(&shifted, None)])
}

#[test]
fn generic_prefix_cannot_hide_owner_move() -> TestResult<()> {
    assert_owner_move_refused("unknown another::<T>")
}

#[test]
fn async_move_prefix_cannot_hide_owner_move() -> TestResult<()> {
    assert_owner_move_refused("unknown async move")
}

#[test]
fn parenthesized_prefix_cannot_hide_owner_move() -> TestResult<()> {
    assert_owner_move_refused("unknown (marker)")
}

#[test]
fn macro_call_prefix_cannot_hide_owner_move() -> TestResult<()> {
    assert_owner_move_refused("unknown call!()")
}

#[test]
fn turbofish_prefix_cannot_hide_owner_move() -> TestResult<()> {
    assert_owner_move_refused("unknown::<T>")
}

#[test]
fn bracket_prefix_cannot_hide_owner_move() -> TestResult<()> {
    assert_owner_move_refused("unknown [fragment]")
}

fn copy_finding(
    db: &Connection,
    template: &str,
    id: &str,
    path: &str,
    line: usize,
    text: &str,
    judged: &str,
) -> TestResult<()> {
    let count = db.execute(
        "INSERT INTO held_findings
             (finding_id, rule, path, line, text, kind, before, after, rule_blob, ticket,
              state, proposal, created_at, updated_at, anchor_commit)
             SELECT ?1, rule, ?2, ?3, ?4, kind, before, after, rule_blob, ticket,
                    state, proposal, created_at, updated_at, ?5
             FROM held_findings WHERE finding_id=?6",
        params![id, path, i64::try_from(line)?, text, judged, template],
    )?;
    assert_eq!(count, 1, "{id} at {path}:{line}");
    Ok(())
}

#[test]
fn unreadable_owners_affect_only_their_sites_in_an_unchanged_file() -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-unchanged-");
    let root = directory.path();
    let repo = root.join("repo");
    let oracle = original_site_answers(root)?;
    let template = oracle
        .cases
        .iter()
        .find(|case| case.name == NAMES_CASE)
        .and_then(|case| case.answer["id"].as_str())
        .ok_or("missing owner fixture")?;
    let cases = [
        (
            "face000000000001",
            "crates/alpha/src/unreadable.rs",
            "fn bad() {\n    let old = 791;\n    unknown::<T> fn hidden() {}\n}\n",
            2,
            None,
        ),
        (
            "face000000000002",
            "crates/alpha/src/readable.rs",
            "fn bad() { unknown::<T> fn hidden() {} }\nfn work() {\n    let old = 791;\n}\n",
            3,
            Some(3),
        ),
    ];
    let judged = commit_sources(
        &repo,
        &oracle.synced_tip,
        cases.iter().map(|&(_, path, source, _, _)| (path, source)),
    )?;
    let tip = commit_owner(
        &repo,
        &judged,
        "crates/alpha/src/other.rs",
        "fn unrelated() {}\n",
    )?;
    let ledger = root.join("ledger.sqlite");
    let db = Connection::open(&ledger)?;
    for (id, path, source, line, _) in cases {
        let text = source.lines().nth(line - 1).ok_or("missing finding line")?;
        copy_finding(&db, template, id, path, line, text, &judged)?;
    }
    db.execute("UPDATE sync SET tip=?1", [&tip])?;
    let output = finding(root, "rules.json", &cases.map(|case| case.0))?;
    let reply = site_reply_at(&output, &tip, &ledger)?;
    let rows = reply["findings"].as_array().ok_or("missing findings")?;
    assert_eq!(rows.len(), cases.len());
    for ((id, path, source, line, expected), row) in cases.into_iter().zip(rows) {
        assert_eq!(row["id"], id, "{source}");
        assert_owner(row, &judged, path, line, expected, source);
    }
    Ok(())
}
