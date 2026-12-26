use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::json;
use tempfile::TempDir;

use super::constants::CHUNK_BYTES;
use super::constants::COMPRESSED_MARK_BYTES;
use super::constants::COMPRESSED_MARKS;
use super::constants::RECORD_END;
use super::file_tail;
use super::file_tail::Cursor;
use super::file_tail::RecordLimits;
use super::file_tail::TailError;
use super::file_tail::TailStop;
use super::file_tail::Visit;
use super::fixture;
use crate::budget::Budget;
use crate::budget::Deadline;

const LIMITS: RecordLimits = RecordLimits { record_bytes: 64 };

/// The most bytes that `cursor_at_end` reads.
const END_BYTES: u64 = COMPRESSED_MARK_BYTES as u64 + 1;

fn file_with(content: &[u8]) -> (TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("transcript.jsonl");
    fs::write(&path, content).unwrap();
    (directory, path)
}

fn append(path: &Path, content: &[u8]) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(content)
        .unwrap();
}

fn end_of(path: &Path) -> Cursor {
    file_tail::cursor_at_end(path, &mut fixture::budget(END_BYTES)).unwrap()
}

fn read_all(cursor: &Cursor, budget: &mut Budget) -> (Vec<String>, Result<Cursor, TailStop>) {
    let mut records = Vec::new();
    let result = file_tail::read_records(cursor, LIMITS, budget, |record| {
        records.push(String::from_utf8(record.to_vec()).unwrap());
        Visit::Continue
    });
    (records, result)
}

fn stop_of(cursor: &Cursor) -> TailStop {
    read_all(cursor, &mut fixture::budget(1_000)).1.unwrap_err()
}

fn cursor_in(stop: TailStop) -> Cursor {
    let cursor = match stop {
        TailStop::OversizedRecord(cursor)
        | TailStop::Allowance(cursor)
        | TailStop::Deadline(cursor) => Some(cursor),
        _ => None,
    };
    cursor.unwrap()
}

#[test]
fn the_end_of_a_large_file_costs_only_its_new_bytes() {
    let (_directory, path) = file_with(b"");
    let file = File::options().write(true).open(&path).unwrap();
    file.set_len(1_260_000_000).unwrap();
    file.write_all_at(b"\n", 1_259_999_999).unwrap();
    let mut budget = fixture::budget(4_096);
    let cursor = file_tail::cursor_at_end(&path, &mut budget).unwrap();
    assert_eq!(budget.reads.used(), END_BYTES);

    append(&path, b"{\"text\":\"twenty-nine bytes!\"}\n");
    assert_eq!(fs::metadata(&path).unwrap().len(), 1_260_000_030);
    let (records, result) = read_all(&cursor, &mut budget);
    assert_eq!(records, ["{\"text\":\"twenty-nine bytes!\"}"]);
    assert_eq!(result.unwrap(), end_of(&path));
    // The last byte again, and the 30 new bytes.
    assert_eq!(budget.reads.used(), END_BYTES + 31);
}

#[test]
fn a_changed_file_stops_with_its_cause() {
    let (_directory, path) = file_with(b"one\ntwo\n");
    let cursor = end_of(&path);

    let file = File::options().write(true).open(&path).unwrap();
    file.write_all_at(b"x", 7).unwrap();
    assert!(matches!(stop_of(&cursor), TailStop::PositionLost));

    file.set_len(4).unwrap();
    assert!(matches!(stop_of(&cursor), TailStop::Truncated));

    let other = path.with_extension("new");
    fs::write(&other, b"one\ntwo\nthree\n").unwrap();
    // A rename onto a file that exists can wait for the disk.
    fs::remove_file(&path).unwrap();
    fs::rename(&other, &path).unwrap();
    assert!(matches!(stop_of(&cursor), TailStop::Replaced));

    fs::remove_file(&path).unwrap();
    assert!(matches!(stop_of(&cursor), TailStop::Io(_)));
}

#[test]
fn a_named_pipe_in_place_of_the_file_stops_at_once() {
    let (_directory, path) = file_with(b"one\n");
    let cursor = end_of(&path);
    fs::remove_file(&path).unwrap();
    // No program writes to this pipe.
    assert!(
        Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let result = file_tail::cursor_at_end(&path, &mut fixture::budget(END_BYTES));
    assert!(matches!(result, Err(TailError::Read(_))), "{result:?}");
    assert!(matches!(stop_of(&cursor), TailStop::Io(_)));
}

#[test]
fn a_compressed_file_stops() {
    for mark in COMPRESSED_MARKS {
        let (_directory, path) = file_with(b"");
        let cursor = end_of(&path);
        append(&path, mark);
        append(&path, b"rest\n");
        assert!(matches!(stop_of(&cursor), TailStop::Compressed));
    }
}

#[test]
fn the_end_of_a_compressed_file_is_no_position() {
    for mark in COMPRESSED_MARKS {
        let (_directory, path) = file_with(mark);
        append(&path, b"rest\n");
        let result = file_tail::cursor_at_end(&path, &mut fixture::budget(END_BYTES));
        assert!(matches!(result, Err(TailError::Compressed)));
    }
}

#[test]
fn a_cursor_inside_a_record_skips_that_record() {
    let (_directory, path) = file_with(b"one\ntw");
    let cursor = end_of(&path);
    let long_rest = "o".repeat(CHUNK_BYTES);
    append(&path, long_rest.as_bytes());

    let (records, result) = read_all(&cursor, &mut fixture::budget(u64::MAX));
    assert_eq!(records, [] as [std::string::String; 0]);
    assert_eq!(result.unwrap(), end_of(&path));

    append(&path, b"\nthree\n\nfour\n");
    let (records, result) = read_all(&cursor, &mut fixture::budget(u64::MAX));
    assert_eq!(records, ["three", "", "four"]);
    assert_eq!(result.unwrap(), end_of(&path));
}

#[test]
fn a_skip_that_uses_up_its_allowance_continues_in_the_next_read() {
    let (_directory, path) = file_with(b"one\ntw");
    let mut cursor = end_of(&path);
    append(&path, "o".repeat(2 * CHUNK_BYTES).as_bytes());
    append(&path, b"\nthree\n");

    // Each read takes the byte before the cursor and one chunk.
    let bytes = CHUNK_BYTES as u64 + 1;
    for _ in 0..2 {
        let (records, result) = read_all(&cursor, &mut fixture::budget(bytes));
        assert_eq!(records, [""; 0]);
        let stop = result.unwrap_err();
        assert!(matches!(stop, TailStop::Allowance(_)), "{stop}");
        cursor = cursor_in(stop);
    }
    let (records, result) = read_all(&cursor, &mut fixture::budget(bytes));
    assert_eq!(records, ["three"]);
    assert_eq!(result.unwrap(), end_of(&path));
}

#[test]
fn a_record_with_no_end_stays_for_the_next_read() {
    let (_directory, path) = file_with(b"");
    let start = end_of(&path);
    append(&path, b"one\ntw");
    let (records, result) = read_all(&start, &mut fixture::budget(1_000));
    let cursor = result.unwrap();
    assert_eq!(records, ["one"]);

    append(&path, b"o\n");
    let (records, result) = read_all(&cursor, &mut fixture::budget(1_000));
    assert_eq!(records, ["two"]);
    assert_eq!(result.unwrap(), end_of(&path));
}

#[test]
fn a_record_above_the_limit_stops_the_read() {
    let (_directory, path) = file_with(b"");
    let cursor = end_of(&path);
    let limit = "a".repeat(LIMITS.record_bytes);
    append(&path, format!("{limit}\n").as_bytes());
    assert_eq!(read_all(&cursor, &mut fixture::budget(1_000)).0, [limit]);

    // A record with no end shows that the read does not wait for one.
    append(&path, "b".repeat(4 * CHUNK_BYTES).as_bytes());
    let mut budget = fixture::budget(u64::MAX);
    let (records, result) = read_all(&cursor, &mut budget);
    assert_eq!(records.len(), 1);
    assert!(matches!(result, Err(TailStop::OversizedRecord(_))));
    assert_eq!(budget.reads.used(), CHUNK_BYTES as u64);
}

#[test]
fn the_read_after_a_record_above_the_limit_gives_the_later_records() {
    // The first record ends in the first chunk, and the second one does not.
    for length in [LIMITS.record_bytes + 1, 2 * CHUNK_BYTES] {
        let (_directory, path) = file_with(b"");
        let start = end_of(&path);
        append(
            &path,
            format!("one\n{}\ntwo\n", "b".repeat(length)).as_bytes(),
        );

        let (records, result) = read_all(&start, &mut fixture::budget(u64::MAX));
        assert_eq!(records, ["one"]);
        let stop = result.unwrap_err();
        assert!(matches!(stop, TailStop::OversizedRecord(_)), "{stop}");

        let (records, result) = read_all(&cursor_in(stop), &mut fixture::budget(u64::MAX));
        assert_eq!(records, ["two"]);
        assert_eq!(result.unwrap(), end_of(&path));
    }
}

#[test]
fn a_record_can_go_above_the_limit_in_its_second_chunk() {
    let (_directory, path) = file_with(b"");
    let start = end_of(&path);
    // The large record has its first 10 bytes in the first chunk.
    let short = "a\n";
    let count = (CHUNK_BYTES - 10) / short.len();
    let large = "b".repeat(LIMITS.record_bytes + 1);
    append(
        &path,
        format!("{}{large}\ntwo\n", short.repeat(count)).as_bytes(),
    );

    let (records, result) = read_all(&start, &mut fixture::budget(u64::MAX));
    assert_eq!(records, vec!["a"; count]);
    let stop = result.unwrap_err();
    assert!(matches!(stop, TailStop::OversizedRecord(_)), "{stop}");

    let (records, result) = read_all(&cursor_in(stop), &mut fixture::budget(u64::MAX));
    assert_eq!(records, ["two"]);
    assert_eq!(result.unwrap(), end_of(&path));
}

#[test]
fn the_visit_and_the_budget_stop_after_a_complete_record() {
    let (_directory, path) = file_with(b"");
    let start = end_of(&path);
    append(&path, b"one\ntwo\n");

    let after_one =
        file_tail::read_records(&start, LIMITS, &mut fixture::budget(1_000), |_| Visit::Stop)
            .unwrap();
    assert_eq!(read_all(&after_one, &mut fixture::budget(1_000)).0, ["two"]);

    let mut small = fixture::budget(6);
    let (records, result) = read_all(&start, &mut small);
    assert_eq!(records, ["one"]);
    assert!(matches!(result, Err(TailStop::Allowance(cursor)) if cursor == after_one));
    assert_eq!(small.reads.used(), 6);

    let mut late = fixture::budget(1_000);
    late.deadline = Deadline::after(Duration::ZERO);
    let (_, result) = read_all(&after_one, &mut late);
    assert!(matches!(result, Err(TailStop::Deadline(cursor)) if cursor == after_one));
    assert_eq!(late.reads.used(), 0);
}

#[test]
fn a_cursor_keeps_its_position_in_json() {
    let (_directory, path) = file_with(b"one\n");
    let cursor = end_of(&path);
    let text = serde_json::to_string(&cursor).unwrap();
    assert_eq!(serde_json::from_str::<Cursor>(&text).unwrap(), cursor);
}

#[test]
fn a_cursor_with_an_impossible_position_is_refused() {
    let (_directory, path) = file_with(b"one\n");
    let mut value = serde_json::to_value(end_of(&path)).unwrap();
    assert_eq!(
        value["position"],
        json!({"after": {"offset": 4, "byte": RECORD_END}})
    );
    for position in [
        json!({"after": {"offset": 0, "byte": RECORD_END}}),
        json!({"after": {"offset": 4}}),
        json!({"start_of_file": {"offset": 4}}),
    ] {
        value["position"] = position;
        assert!(
            serde_json::from_value::<Cursor>(value.clone()).is_err(),
            "{value}"
        );
    }
}

#[test]
fn a_tail_starts_with_the_first_complete_record_in_range() {
    let (_directory, path) = file_with(b"first\nlast\n");
    for (bytes, expected) in [
        (20, vec!["first", "last"]),
        (8, vec!["last"]),
        (5, vec!["last"]),
    ] {
        let budget = &mut fixture::budget(100);
        let cursor = file_tail::cursor_before_end(&path, bytes, budget).unwrap();
        let (records, end) = read_all(&cursor, budget);
        assert_eq!(end.unwrap(), end_of(&path));
        assert_eq!(records, expected, "{bytes}");
    }
}

#[test]
fn a_tail_refuses_a_compressed_file_even_from_the_start() {
    for mark in COMPRESSED_MARKS {
        let (_directory, path) = file_with(mark);
        let result = file_tail::cursor_before_end(&path, 100, &mut fixture::budget(100));
        assert!(matches!(result, Err(TailError::Compressed)), "{result:?}");
    }
}
