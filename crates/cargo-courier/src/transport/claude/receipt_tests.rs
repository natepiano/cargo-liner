//! The search for a transcript and the check of its new records.

use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs as unix_fs;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::Conversation;
use super::body;
use super::constants::MAX_PROJECTS;
use super::constants::RECORD_FIELD_BYTES;
use super::constants::TRANSCRIPT_EXTENSION;
use super::receipt;
use crate::bounded::file_tail::Cursor;
use crate::bounded::fixture;
use crate::bounded::fixture::COMPRESSED_MARK;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::tests;
use crate::config::Settings;
use crate::shared_fixture;
use crate::transport::ReceiptCheck;
use crate::transport::RouteError;
use crate::transport::StopReason;
use crate::transport::receipt::stopped;

/// The records of an input that arrived while the conversation was at work.
const BUSY: &str = include_str!("../../../tests/fixtures/claude_transcript/busy.jsonl");
/// A record without a use for the check.
const EARLIER: &str = "{\"type\":\"summary\",\"text\":\"a\"}\n";
/// The records of an input that arrived while the conversation was idle.
const IDLE: &str = include_str!("../../../tests/fixtures/claude_transcript/idle.jsonl");
const PROJECT: &str = "project";
/// The conversation of the records.
const SESSION: &str = "c-recipient";
/// The text of the input in the records.
const TEXT: &str = "Say \"yes\" when the <agent-message> tag is ready.\n\
                    Delivery ID: 00000000-0000-7000-8000-000000000001";

/// A folder of projects with one transcript.
struct Fixture {
    folder: TempDir,
}

impl Fixture {
    /// The transcript has the records `start`.
    fn new(start: &str) -> Self {
        let fixture = Self {
            folder: TempDir::new().unwrap(),
        };
        fixture.add_transcript(PROJECT, start);
        fixture
    }

    fn add_transcript(&self, project: &str, start: &str) {
        let project = self.folder.path().join(project);
        fs::create_dir(&project).unwrap();
        fs::write(transcript_in(&project), start).unwrap();
    }

    fn transcript(&self) -> PathBuf { transcript_in(&self.folder.path().join(PROJECT)) }

    fn append(&self, records: &[u8]) {
        let mut file = OpenOptions::new()
            .append(true)
            .open(self.transcript())
            .unwrap();
        file.write_all(records).unwrap();
    }

    fn find(&self) -> Result<Cursor, RouteError> {
        receipt::transcript_end(self.folder.path(), SESSION, &mut tests::ample())
    }

    fn end(&self) -> Cursor { self.find().unwrap() }

    fn settings(&self) -> Settings { Settings::load(self.folder.path()) }
}

fn transcript_in(project: &Path) -> PathBuf {
    project.join(format!("{SESSION}.{TRANSCRIPT_EXTENSION}"))
}

fn check(cursor: &mut Cursor, budget: &mut Budget) -> ReceiptCheck {
    receipt::check(cursor, SESSION, &receipt::expected_text(TEXT), budget)
}

/// Whether `record` alone proves that the conversation read the input.
fn proves_read(record: &str) -> bool {
    receipt::proves_read(record.as_bytes(), SESSION, &receipt::expected_text(TEXT))
}

/// The last record of `records`, with its line end.
fn last_record(records: &str) -> &str { records.split_inclusive('\n').next_back().unwrap() }

#[test]
fn an_input_after_the_cursor_is_confirmed_inside_one_page() {
    for records in [IDLE, BUSY] {
        let fixture = Fixture::new(EARLIER);
        let mut cursor = fixture.end();
        fixture.append(records.as_bytes());
        let start = cursor.clone();
        let mut budget = fixture::budget(fixture.settings().receipts.page_bytes);
        assert_eq!(check(&mut cursor, &mut budget), ReceiptCheck::Confirmed);
        assert_eq!(cursor, start);
    }
}

#[test]
fn an_input_before_the_cursor_is_not_found() {
    let fixture = Fixture::new(IDLE);
    let mut cursor = fixture.end();
    fixture.append(EARLIER.as_bytes());
    let answer = check(&mut cursor, &mut tests::ample());
    assert_eq!(answer, ReceiptCheck::NotFound);
    assert_eq!(cursor, fixture.end());
}

#[test]
fn an_input_in_the_queue_is_queued_until_the_conversation_reads_it() {
    for records in [IDLE, BUSY] {
        let fixture = Fixture::new(EARLIER);
        let mut cursor = fixture.end();
        let queue = records.strip_suffix(last_record(records)).unwrap();
        assert!(queue.contains("enqueue"));
        fixture.append(queue.as_bytes());
        let answer = check(&mut cursor, &mut tests::ample());
        assert_eq!(answer, ReceiptCheck::Queued);
        assert!(!queue.lines().any(proves_read));

        fixture.append(last_record(records).as_bytes());
        assert!(proves_read(last_record(records)));
        let answer = check(&mut cursor, &mut tests::ample());
        assert_eq!(answer, ReceiptCheck::Confirmed);
    }
}

#[test]
fn a_text_with_one_other_byte_is_not_found() {
    for records in [IDLE, BUSY] {
        let fixture = Fixture::new(EARLIER);
        let mut cursor = fixture.end();
        fixture.append(records.as_bytes());
        let text = TEXT.replace("yes", "yet");
        let expected = receipt::expected_text(&text);
        let answer = receipt::check(&mut cursor, SESSION, &expected, &mut tests::ample());
        assert_eq!(answer, ReceiptCheck::NotFound);
    }
}

#[test]
fn only_a_peer_input_of_the_conversation_is_a_receipt() {
    for changes in [
        json!({ "sessionId": "c-other" }),
        json!({ "isSidechain": true }),
        json!({ "origin": { "kind": "human" } }),
        json!({ "type": "assistant" }),
    ] {
        let fixture = Fixture::new(EARLIER);
        let mut cursor = fixture.end();
        let record: Value = serde_json::from_str(last_record(IDLE)).unwrap();
        let record = shared_fixture::changed(record, &changes);
        fixture.append(format!("{record}\n").as_bytes());
        let answer = check(&mut cursor, &mut tests::ample());
        assert_eq!(answer, ReceiptCheck::NotFound, "{changes}");
        assert!(!proves_read(&record.to_string()), "{changes}");
    }
}

#[test]
fn only_the_exact_text_in_the_queue_of_the_conversation_is_queued() {
    let row: Value = serde_json::from_str(IDLE.lines().next().unwrap()).unwrap();
    // The other text has the same delivery ID.
    let other_text = row["content"].as_str().unwrap().replace("yes", "yet");
    for (changes, expected) in [
        (json!({}), ReceiptCheck::Queued),
        (json!({ "sessionId": "c-other" }), ReceiptCheck::NotFound),
        (json!({ "content": other_text }), ReceiptCheck::NotFound),
        (json!({ "content": 1 }), ReceiptCheck::NotFound),
        (json!({ "operation": "remove" }), ReceiptCheck::NotFound),
        (json!({ "type": "other" }), ReceiptCheck::NotFound),
    ] {
        let fixture = Fixture::new(EARLIER);
        let mut cursor = fixture.end();
        let row = shared_fixture::changed(row.clone(), &changes);
        fixture.append(format!("{row}\n").as_bytes());
        let answer = check(&mut cursor, &mut tests::ample());
        assert_eq!(answer, expected, "{changes}");
    }
}

#[test]
fn a_changed_file_stops_the_check() {
    let replace: fn(&Path) = |path| {
        // The old file still exists here, so the new one has another identity.
        let new = path.with_extension("new");
        fs::write(&new, format!("{EARLIER}{IDLE}")).unwrap();
        fs::rename(new, path).unwrap();
    };
    let truncate: fn(&Path) = |path| {
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_len(1).unwrap();
    };
    let change_last_byte: fn(&Path) = |path| {
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.write_all_at(b" ", EARLIER.len() as u64 - 1).unwrap();
    };
    let remove: fn(&Path) = |path| fs::remove_file(path).unwrap();
    for (change, reason) in [
        (replace, StopReason::Replaced),
        (truncate, StopReason::Truncated),
        (change_last_byte, StopReason::PositionLost),
        (remove, StopReason::Unreadable),
    ] {
        let fixture = Fixture::new(EARLIER);
        let start = fixture.end();
        let mut cursor = start.clone();
        change(&fixture.transcript());
        let answer = check(&mut cursor, &mut tests::ample());
        assert_eq!(answer, ReceiptCheck::Stopped(reason));
        assert_eq!(cursor, start);
    }
}

#[test]
fn a_compressed_file_stops_the_check() {
    let fixture = Fixture::new("");
    let mut cursor = fixture.end();
    fixture.append(COMPRESSED_MARK);
    assert_eq!(
        check(&mut cursor, &mut tests::ample()),
        ReceiptCheck::Stopped(StopReason::Compressed)
    );
}

#[test]
fn the_size_of_the_transcript_does_not_change_the_read() {
    let fixture = Fixture::new("");
    let file = OpenOptions::new()
        .write(true)
        .open(fixture.transcript())
        .unwrap();
    file.set_len(1_260_000_030 - EARLIER.len() as u64).unwrap();
    fixture.append(EARLIER.as_bytes());
    assert_eq!(file.metadata().unwrap().len(), 1_260_000_030);

    let mut budget = fixture::budget(300 * 1_024 - 1);
    let mut cursor = receipt::transcript_end(fixture.folder.path(), SESSION, &mut budget).unwrap();
    fixture.append(IDLE.as_bytes());
    assert_eq!(check(&mut cursor, &mut budget), ReceiptCheck::Confirmed);
}

#[test]
fn a_check_without_a_budget_reads_nothing() {
    let fixture = Fixture::new(EARLIER);
    let start = fixture.end();
    fixture.append(IDLE.as_bytes());
    let no_time = Budget {
        deadline: Deadline::after(Duration::ZERO),
        ..tests::ample()
    };
    for (mut budget, reason) in [
        (fixture::budget(0), StopReason::Allowance),
        (no_time, StopReason::Deadline),
    ] {
        let mut cursor = start.clone();
        let answer = check(&mut cursor, &mut budget);
        assert_eq!(answer, ReceiptCheck::Stopped(reason));
        assert_eq!(cursor, start);
        assert_eq!(budget.reads.used(), 0);
    }
}

#[test]
fn a_record_that_is_too_large_for_the_input_is_passed() {
    let fixture = Fixture::new(EARLIER);
    let mut cursor = fixture.end();
    let large = format!("\"{}\"\n", "x".repeat(4 * RECORD_FIELD_BYTES));
    fixture.append(format!("{large}{large}{IDLE}").as_bytes());
    let mut budget = fixture::budget(fixture.settings().receipts.check_bytes);
    assert_eq!(check(&mut cursor, &mut budget), ReceiptCheck::Confirmed);
}

#[test]
fn the_smallest_check_reads_a_full_group_and_passes_a_larger_record() {
    let encoded = Value::from(body::encode(TEXT)).to_string();
    for records in [IDLE, BUSY] {
        let fixture = Fixture::new(EARLIER);
        let mut cursor = fixture.end();
        let group_bytes = fixture.settings().batch.bytes;
        let text = "a".repeat(usize::try_from(group_bytes).unwrap());
        let record = last_record(records).replace(encoded.trim_matches('"'), &text);
        assert!(record.len() > 2 * text.len());
        let check_bytes = receipt::smallest_check(group_bytes);
        let larger = "a".repeat(usize::try_from(check_bytes).unwrap());
        fixture.append(format!("{larger}\n{record}").as_bytes());
        let expected_text = receipt::expected_text(&text);
        // The first check uses all its bytes for the larger record.
        for expected in [
            ReceiptCheck::Stopped(StopReason::Allowance),
            ReceiptCheck::Confirmed,
        ] {
            let mut budget = fixture::budget(check_bytes);
            let answer = receipt::check(&mut cursor, SESSION, &expected_text, &mut budget);
            assert_eq!(answer, expected);
        }
    }
}

#[test]
fn a_record_that_can_be_the_input_stays_for_a_check_with_more_bytes() {
    let fixture = Fixture::new(EARLIER);
    let start = fixture.end();
    let mut cursor = start.clone();
    let record = last_record(IDLE);
    fixture.append(record.as_bytes());
    let mut budget = fixture::budget(record.len() as u64 / 2);
    assert_eq!(
        check(&mut cursor, &mut budget),
        ReceiptCheck::Stopped(StopReason::OversizedRecord)
    );
    assert_eq!(cursor, start);
    let answer = check(&mut cursor, &mut tests::ample());
    assert_eq!(answer, ReceiptCheck::Confirmed);
}

#[test]
fn a_check_continues_where_the_last_one_used_its_bytes() {
    let bytes = Fixture::new(EARLIER).settings().receipts.check_bytes;
    // The other records use more than one check and less than two.
    let mut others = String::new();
    while (others.len() as u64) < bytes * 5 / 4 {
        others.push_str(EARLIER);
    }
    let read_record = last_record(IDLE);
    let queue = IDLE.strip_suffix(read_record).unwrap();
    for (records, first) in [
        (
            format!("{others}{IDLE}"),
            ReceiptCheck::Stopped(StopReason::Allowance),
        ),
        // The stop does not hide the queue row before it, and the row does not hide the stop.
        (
            format!("{queue}{others}{read_record}"),
            ReceiptCheck::QueuedThenStopped(StopReason::Allowance),
        ),
    ] {
        let fixture = Fixture::new(EARLIER);
        let mut cursor = fixture.end();
        fixture.append(records.as_bytes());
        for expected in [first, ReceiptCheck::Confirmed] {
            let mut budget = fixture::budget(bytes);
            assert_eq!(check(&mut cursor, &mut budget), expected);
        }
    }
}

#[test]
fn a_stop_after_the_queue_row_gives_both_facts() {
    for reason in [
        StopReason::Replaced,
        StopReason::Truncated,
        StopReason::PositionLost,
        StopReason::Compressed,
        StopReason::OversizedRecord,
        StopReason::Allowance,
        StopReason::Deadline,
        StopReason::Unreadable,
    ] {
        for (found, expected) in [
            (
                ReceiptCheck::Queued,
                ReceiptCheck::QueuedThenStopped(reason),
            ),
            (ReceiptCheck::NotFound, ReceiptCheck::Stopped(reason)),
        ] {
            assert_eq!(stopped(found, reason), expected);
        }
    }
}

#[test]
fn a_linked_project_folder_has_the_same_transcript() {
    let fixture = Fixture::new(EARLIER);
    let end = fixture.end();
    let root = fixture.folder.path();
    unix_fs::symlink(root.join(PROJECT), root.join("link")).unwrap();
    // The other entries of the folder have no transcript of the conversation.
    unix_fs::symlink(root.join("absent"), root.join("broken")).unwrap();
    fs::create_dir(root.join("other")).unwrap();
    fs::write(root.join("file"), "").unwrap();
    assert_eq!(fixture.end(), end);
}

#[test]
fn a_conversation_needs_exactly_one_transcript() {
    let fixture = Fixture::new(EARLIER);
    let sessions = fixture.folder.path().join("missing");
    let look = |id| {
        Conversation::in_folders(
            &sessions,
            fixture.folder.path(),
            id,
            tests::ample().deadline,
        )
    };
    assert_eq!(look("c-other"), Conversation::Incomplete);
    assert_eq!(look(SESSION), Conversation::Exists);
    fixture.add_transcript("other", EARLIER);
    assert_eq!(look(SESSION), Conversation::Exists);
    let result = fixture.find();
    assert!(matches!(result, Err(RouteError::SeveralTranscripts)));

    let result = receipt::transcript_end(fixture.folder.path(), "c-other", &mut tests::ample());
    assert!(matches!(result, Err(RouteError::NoTranscript)));
}

#[test]
fn a_compressed_transcript_gives_no_route() {
    let fixture = Fixture::new("");
    fixture.append(COMPRESSED_MARK);
    assert!(matches!(fixture.find(), Err(RouteError::Read(_))));
}

#[test]
fn the_search_has_a_limit() {
    let fixture = Fixture::new(EARLIER);
    for index in 1..MAX_PROJECTS {
        fs::write(fixture.folder.path().join(index.to_string()), "").unwrap();
    }
    assert!(fixture.find().is_ok());
    fs::write(fixture.folder.path().join("last"), "").unwrap();
    assert!(matches!(fixture.find(), Err(RouteError::Read(_))));

    let mut no_time = Budget {
        deadline: Deadline::after(Duration::ZERO),
        ..tests::ample()
    };
    let result = receipt::transcript_end(fixture.folder.path(), SESSION, &mut no_time);
    assert!(matches!(result, Err(RouteError::Deadline(_))));
}
