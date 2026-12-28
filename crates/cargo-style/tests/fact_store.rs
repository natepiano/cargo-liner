//! Check fact replies from Git objects through the reader protocol.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "../src/child_wait.rs"]
mod child_wait;
#[path = "support/git_command.rs"]
mod git_command;
#[path = "../src/state_directory.rs"]
mod state_directory;
#[path = "../src/test_process.rs"]
#[expect(dead_code, reason = "This test uses only part of the process runner.")]
mod test_process;
#[path = "support/test_result.rs"]
mod test_result;
#[path = "support/wal.rs"]
mod wal;

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::slice;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use git_command::git_input;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;
use state_directory::STATE_DIRECTORY;
use tempfile::TempDir;
use test_process::TestProcess;
use test_process::private_directory;
use test_result::TestResult;
use wal::WalSnapshot;
use wal::read_wal;

const REPOSITORY_NAME: &str = "repository";
const ALL_FACTS: [&str; 6] = [
    "tokens",
    "lines",
    "names",
    "module_scan",
    "declarations",
    "rust_code",
];
const SAMPLE_SOURCE: &[u8] = b"fn sample() { sample(); }\n";

struct RepositoryFixture {
    directory: TempDir,
}

impl RepositoryFixture {
    fn new() -> TestResult<Self> {
        let directory = private_directory("cargo-style-cache-");
        let fixture = Self { directory };
        let repository = fixture.repository();
        std::fs::create_dir(&repository)?;
        git_input(&repository, &["init", "-q", "--object-format=sha1"], &[])?;
        git_input(&repository, &["config", "user.name", "Reader Test"], &[])?;
        git_input(
            &repository,
            &["config", "user.email", "reader@example.invalid"],
            &[],
        )?;
        Ok(fixture)
    }

    fn repository(&self) -> PathBuf { self.directory.path().join(REPOSITORY_NAME) }

    fn state(&self) -> PathBuf { self.directory.path().join("state") }

    fn database(&self) -> PathBuf { self.state().join(REPOSITORY_NAME).join(FACT_DATABASE_NAME) }

    fn unavailable_state(&self) -> TestResult<PathBuf> {
        let state = self.directory.path().join("unavailable-state");
        std::fs::create_dir(&state)?;
        // A file at the repository state path prevents cache creation for every user.
        std::fs::write(state.join(REPOSITORY_NAME), [])?;
        Ok(state)
    }

    fn write_blob(&self, bytes: &[u8]) -> TestResult<String> {
        git_input(&self.repository(), &["hash-object", "-w", "--stdin"], bytes)
    }

    fn commit_files(&self, files: &[(&str, &[u8])]) -> TestResult<String> {
        let repository = self.repository();
        for &(name, bytes) in files {
            std::fs::write(repository.join(name), bytes)?;
        }
        git_input(&repository, &["add", "."], &[])?;
        git_input(&repository, &["commit", "-qm", "Add reader fixtures"], &[])?;
        git_input(&repository, &["rev-parse", "HEAD"], &[])
    }

    fn explicit_request(&self, blobs: &[String], facts: &[&str]) -> Value {
        json!({"repository":self.repository(), "commits":[], "blobs":blobs, "facts":facts})
    }

    fn read(&self, request: &Value, parses: usize) -> TestResult<Output> {
        let output = answer(reader(&self.state()).env(PARSE_COUNT_ENV, "1"), request)?;
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("cargo-style: parsed {parses} blobs\n"),
        );
        Ok(output)
    }
}

fn reader(state: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .env(STATE_DIRECTORY, state)
        .env_remove(PARSE_COUNT_ENV)
        .env_remove("GIT_NO_REPLACE_OBJECTS")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("LC_ALL", "C")
        .env("RAYON_NUM_THREADS", "2");
    command
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn answer(command: &mut Command, request: &Value) -> TestResult<Output> {
    let output = TestProcess::start(command)?.output_with_input(&serde_json::to_vec(request)?)?;
    assert_success(&output);
    Ok(output)
}

fn reply_lines(output: &Output) -> TestResult<Vec<Value>> {
    Ok(std::str::from_utf8(&output.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?)
}

fn coverage_ledger(path: &Path, commit: &str) -> TestResult<()> {
    let ledger = Connection::open(path)?;
    ledger.execute_batch(
        "CREATE TABLE schema_version (version INTEGER NOT NULL);
         INSERT INTO schema_version VALUES (52);
         CREATE TABLE ledger_revision (revision INTEGER NOT NULL);
         INSERT INTO ledger_revision VALUES (1);
         CREATE TABLE sync (id INTEGER PRIMARY KEY, tip TEXT, style_branch TEXT);
         CREATE TABLE judgments (
             id INTEGER, rule TEXT, path TEXT, ticket TEXT, recorded_at TEXT, rule_blob TEXT,
             input_fingerprint TEXT, \"commit\" TEXT, verdict TEXT, input_scope TEXT,
             declared_scope TEXT, read_files TEXT
         );
         CREATE VIEW active_judgments AS SELECT * FROM judgments;
         CREATE TABLE listed_rules (tip TEXT, rule TEXT, rule_blob TEXT);
         CREATE TABLE listed_sites (tip TEXT, rule TEXT, path TEXT);",
    )?;
    let _ = ledger.execute("INSERT INTO sync VALUES (1, ?1, '')", [commit])?;
    Ok(())
}

fn prepare_coverage(fixture: &RepositoryFixture, rules: &Value) -> TestResult<()> {
    let root = fixture.directory.path();
    let commit = fixture.commit_files(&[("sample.rs", SAMPLE_SOURCE)])?;
    coverage_ledger(&root.join("ledger.sqlite"), &commit)?;
    std::fs::write(root.join("rules.json"), serde_json::to_vec(rules)?)?;
    Ok(())
}

fn coverage_reply(fixture: &RepositoryFixture, state: &Path) -> TestResult<Output> {
    let root = fixture.directory.path();
    let ledger = root.join("ledger.sqlite");
    let before = std::fs::read(&ledger)?;
    let wal = read_wal(&ledger)?;
    let output = test_process::output(
        reader(state)
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .arg("coverage")
            .arg("--repo")
            .arg(fixture.repository())
            .arg("--ledger")
            .arg(&ledger)
            .arg("--rules")
            .arg(root.join("rules.json")),
    )?;
    assert_success(&output);
    assert_eq!(std::fs::read(&ledger)?, before);
    assert_eq!(read_wal(&ledger)?, wal);
    Ok(output)
}

fn assert_coverage_uses_legacy_store(
    fixture: &RepositoryFixture,
    unavailable: &Path,
) -> TestResult<()> {
    prepare_coverage(fixture, &json!({"rules": {}}))?;
    let fresh = coverage_reply(fixture, unavailable)?.stdout;
    assert_eq!(coverage_reply(fixture, &fixture.state())?.stdout, fresh);

    let database = Connection::open(fixture.database())?;
    let mut stored: Vec<u8> =
        database.query_row("SELECT summary FROM cell_summaries", [], |row| row.get(0))?;
    assert_eq!(
        stored.as_slice(),
        fresh.strip_suffix(b"\n").ok_or("no final newline")?
    );
    // Add JSON whitespace to distinguish a stored reply from a fresh reply.
    stored.push(b' ');
    assert_eq!(
        database.execute("UPDATE cell_summaries SET summary = ?1", [&stored])?,
        1
    );
    drop(database);

    stored.push(b'\n');
    let warm = coverage_reply(fixture, &fixture.state())?.stdout;
    assert_eq!(warm, stored);
    assert_eq!(
        serde_json::from_slice::<Value>(&warm)?,
        serde_json::from_slice::<Value>(&fresh)?
    );
    let database = Connection::open(fixture.database())?;
    let reading: String = database.query_row(
        "SELECT reading FROM blob_readings WHERE blob_id = 'legacy-blob'",
        [],
        |row| row.get(0),
    )?;
    let last_use: i64 = database.query_row(
        "SELECT last_use FROM reader_versions WHERE reader_version = 'legacy-version'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(reading, "legacy-reading");
    assert_eq!(last_use, 1);
    Ok(())
}

#[test]
fn a_damaged_fact_database_does_not_change_the_reply() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    prepare_coverage(&fixture, &json!({"rules": {}}))?;
    let fresh = coverage_reply(&fixture, &fixture.state())?;
    assert_eq!(fresh.status.code(), Some(0));
    let database = fixture.database();
    let connection = Connection::open(&database)?;
    let summaries: i64 =
        connection.query_row("SELECT count(*) FROM cell_summaries", [], |row| row.get(0))?;
    assert_eq!(summaries, 1);
    let page_size: i64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    let root_page: i64 = connection.query_row(
        "SELECT rootpage FROM sqlite_master WHERE type = 'table' AND name = 'cell_summaries'",
        [],
        |row| row.get(0),
    )?;
    drop(connection);
    assert_eq!(read_wal(&database)?, WalSnapshot::Absent);
    let mut bytes = std::fs::read(&database)?;
    let truncated = bytes[..bytes.len() / 2].to_vec();
    let page_size = usize::try_from(page_size)?;
    let start = (usize::try_from(root_page)? - 1) * page_size;
    bytes[start..start + page_size].fill(0xA5);
    for (damage, image) in [("truncated", truncated), ("cell_summaries", bytes)] {
        assert_eq!(read_wal(&database)?, WalSnapshot::Absent);
        std::fs::write(&database, image)?;
        let reply = coverage_reply(&fixture, &fixture.state())?;
        assert_eq!(reply.status, fresh.status, "{damage}");
        assert_eq!(reply.stdout, fresh.stdout, "{damage}");
        assert_ne!(reply.stderr, [] as [u8; 0]);
    }
    Ok(())
}

#[test]
fn a_damaged_code_identity_is_calculated_again() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    let repository = fixture.repository();
    std::fs::create_dir_all(repository.join("docs/style"))?;
    let judged = fixture.commit_files(&[
        (
            "docs/style/modules.md",
            b"---\ntier: C\nfamily: modules\ninput_scope: file\n---\n\nCheck modules.\n",
        ),
        ("sample.rs", b"// At judgment.\nfn sample() { sample(); }\n"),
    ])?;
    let objects = git_input(
        &repository,
        &["rev-parse", "HEAD:sample.rs", "HEAD:docs/style/modules.md"],
        &[],
    )?;
    let (blob, pin) = objects.split_once('\n').ok_or("missing rule blob")?;
    let rule = "local:docs/style/modules.md";
    prepare_coverage(
        &fixture,
        &json!({"rules": {(rule): {
            "tier": "C", "family": "modules", "input_scope": "file",
            "blob": pin, "identities": {(pin): pin},
            "surface": null, "reach": null, "mechanism": null
        }}}),
    )?;
    let ledger = Connection::open(fixture.directory.path().join("ledger.sqlite"))?;
    // Without ledger_revision, a cell summary cannot bypass the blob comparison.
    ledger.execute_batch("DROP TABLE ledger_revision")?;
    let inserted = ledger.execute(
        "INSERT INTO judgments VALUES (
            1, ?1, 'sample.rs', 'read', '2026-01-01T00:00:00Z', ?2,
            ?3, ?4, 'clean', 'file', 'rule', 'null'
        )",
        [rule, pin, blob, &judged],
    )?;
    assert_eq!(inserted, 1);
    drop(ledger);

    let fresh = coverage_reply(&fixture, &fixture.state())?;
    let database = fixture.database();
    let identity = || {
        Connection::open(&database)?.query_row(
            "SELECT identity FROM blob_code_identities WHERE blob_id = ?1",
            [blob],
            |row| row.get::<_, String>(0),
        )
    };
    let original = identity()?;
    let changed = Connection::open(&database)?.execute(
        "UPDATE blob_code_identities SET identity = 'invalid' WHERE blob_id = ?1",
        [blob],
    )?;
    assert_eq!(changed, 1);
    let reply = coverage_reply(&fixture, &fixture.state())?;
    assert_eq!(reply.status, fresh.status);
    assert_eq!(reply.stdout, fresh.stdout);
    assert_eq!(reply.stderr, fresh.stderr);
    assert_eq!(identity()?, original);
    Ok(())
}

#[test]
fn facts_replies_match_with_and_without_a_usable_store() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    let blob = fixture.write_blob(SAMPLE_SOURCE)?;
    let request = fixture.explicit_request(&[blob], &ALL_FACTS);
    let database = fixture.database();
    std::fs::create_dir_all(fixture.state().join(REPOSITORY_NAME))?;
    Connection::open(&database)?.execute_batch(
        "CREATE TABLE membership_summaries (
            summary_key TEXT NOT NULL,
            program_version TEXT NOT NULL,
            membership TEXT NOT NULL,
            PRIMARY KEY (summary_key, program_version)
        ) WITHOUT ROWID;
        CREATE TABLE blob_readings (
            blob_id TEXT NOT NULL,
            reader_version TEXT NOT NULL,
            reading TEXT NOT NULL,
            UNIQUE (blob_id, reader_version)
        );
        CREATE TABLE reader_versions (
            reader_version TEXT PRIMARY KEY,
            last_use INTEGER NOT NULL
        ) WITHOUT ROWID;
        INSERT INTO reader_versions VALUES ('legacy-version', 1);
        INSERT INTO blob_readings VALUES ('legacy-blob', 'legacy-version', 'legacy-reading');",
    )?;
    let before = std::fs::read(&database)?;

    let available = answer(&mut reader(&fixture.state()), &request)?;
    let unavailable_state = fixture.unavailable_state()?;
    let unavailable = answer(&mut reader(&unavailable_state), &request)?;
    assert_eq!(reply_lines(&available)?.len(), ALL_FACTS.len());
    assert_eq!(available.stdout, unavailable.stdout);
    assert_eq!(available.stderr.as_slice(), b"");
    assert_eq!(unavailable.stderr.as_slice(), b"");
    assert_eq!(std::fs::read(database)?, before);
    assert_coverage_uses_legacy_store(&fixture, &unavailable_state)
}

#[test]
fn two_paths_with_the_same_blob_id_parse_once() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    let commit =
        fixture.commit_files(&[("first.rs", SAMPLE_SOURCE), ("second.rs", SAMPLE_SOURCE)])?;
    let request = json!({"repository":fixture.repository(), "commits":[commit], "facts":["lines"]});
    let output = fixture.read(&request, 1)?;
    assert_eq!(reply_lines(&output)?.len(), 1);
    Ok(())
}

#[test]
fn malformed_utf8_has_tokens_and_no_code_identity() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    let blob = fixture.write_blob(b"fn sample() {} // \xff\n")?;
    let request = fixture.explicit_request(slice::from_ref(&blob), &["rust_code", "tokens"]);
    let output = fixture.read(&request, 1)?;
    let lines = reply_lines(&output)?;
    assert!(lines.contains(&json!({"blob":blob, "fact":"rust_code", "unreadable":"not_utf8"})));
    assert!(
        lines
            .iter()
            .any(|line| line["fact"] == "tokens" && line["value"].is_array())
    );
    Ok(())
}

#[test]
fn a_missing_object_is_read_after_it_appears() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    let blob = git_input(
        &fixture.repository(),
        &["hash-object", "--stdin"],
        SAMPLE_SOURCE,
    )?;
    let request = fixture.explicit_request(slice::from_ref(&blob), &["lines"]);
    let missing = fixture.read(&request, 0)?;
    assert_eq!(
        reply_lines(&missing)?,
        [json!({"blob":blob, "fact":"lines", "unreadable":"missing_blob"})],
    );
    assert_eq!(fixture.write_blob(SAMPLE_SOURCE)?, blob);
    let found = fixture.read(&request, 1)?;
    assert_eq!(
        reply_lines(&found)?,
        [json!({"blob":blob, "fact":"lines", "value":1})]
    );
    Ok(())
}

#[test]
fn a_removed_object_is_reported_missing() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    let blob = fixture.write_blob(SAMPLE_SOURCE)?;
    let request = fixture.explicit_request(slice::from_ref(&blob), &["lines"]);
    let cold = fixture.read(&request, 1)?;
    assert_eq!(
        reply_lines(&cold)?,
        [json!({"blob":blob, "fact":"lines", "value":1})],
    );

    let (prefix, suffix) = blob.split_at(2);
    std::fs::remove_file(
        fixture
            .repository()
            .join(".git/objects")
            .join(prefix)
            .join(suffix),
    )?;
    let missing = fixture.read(&request, 0)?;
    assert_eq!(
        reply_lines(&missing)?,
        [json!({"blob":blob, "fact":"lines", "unreadable":"missing_blob"})],
    );
    Ok(())
}

#[test]
fn facts_requests_ignore_blob_replacements() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    let repository = fixture.repository();
    let blob = fixture.write_blob(SAMPLE_SOURCE)?;
    let replacement = fixture.write_blob(b"fn sample() {}\nfn extra() {}\n")?;
    let request = fixture.explicit_request(slice::from_ref(&blob), &["lines"]);
    let expected = [json!({"blob":blob, "fact":"lines", "value":1})];
    assert_eq!(reply_lines(&fixture.read(&request, 1)?)?, expected);

    // gix 0.89 loads replacement refs when core.useReplaceRefs is false.
    git_input(
        &repository,
        &["config", "core.useReplaceRefs", "false"],
        &[],
    )?;
    git_input(&repository, &["replace", &blob, &replacement], &[])?;
    assert_eq!(reply_lines(&fixture.read(&request, 1)?)?, expected);
    Ok(())
}

#[test]
fn a_facts_request_propagates_a_pack_index_error() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    let repository = fixture.repository();
    let blob = fixture.write_blob(SAMPLE_SOURCE)?;
    let pack = git_input(
        &repository,
        &["pack-objects", ".git/objects/pack/pack"],
        format!("{blob}\n").as_bytes(),
    )?;
    let objects = repository.join(".git/objects");
    let (prefix, suffix) = blob.split_at(2);
    std::fs::remove_file(objects.join(prefix).join(suffix))?;

    let request = fixture.explicit_request(slice::from_ref(&blob), &["lines"]);
    fixture.read(&request, 1)?;
    let index = objects.join("pack").join(format!("pack-{pack}.idx"));
    std::fs::remove_file(&index)?;
    std::fs::write(index, b"invalid pack index")?;

    let output = TestProcess::start(&mut reader(&fixture.state()))?
        .output_with_input(&serde_json::to_vec(&request)?)?;
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{diagnostic}");
    assert_eq!(output.stdout.as_slice(), b"");
    assert!(
        diagnostic.contains(&format!("cannot read blob {blob}")),
        "{diagnostic}"
    );
    Ok(())
}

#[test]
fn an_explicit_blob_request_parses_only_the_object_named_by_one_path() -> TestResult<()> {
    let fixture = RepositoryFixture::new()?;
    fixture.commit_files(&[
        ("requested.rs", SAMPLE_SOURCE),
        ("other.rs", b"fn other() {}\n"),
    ])?;
    let blob = git_input(
        &fixture.repository(),
        &["rev-parse", "HEAD:requested.rs"],
        &[],
    )?;
    let request = fixture.explicit_request(slice::from_ref(&blob), &["lines"]);
    let output = fixture.read(&request, 1)?;
    assert_eq!(
        reply_lines(&output)?,
        [json!({"blob":blob, "fact":"lines", "value":1})]
    );
    Ok(())
}
