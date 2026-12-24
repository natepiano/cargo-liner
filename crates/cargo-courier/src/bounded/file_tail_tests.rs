use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use tempfile::TempDir;

use super::constants::CHUNK_BYTES;
use super::file_tail;
use super::file_tail::Cursor;
use super::file_tail::RecordLimits;
use super::file_tail::TailStop;
use super::file_tail::Visit;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;

const LIMITS: RecordLimits = RecordLimits { record_bytes: 64 };

fn budget(bytes: u64) -> Budget {
    Budget {
        reads:    ReadAllowance::new(bytes),
        deadline: Deadline::after(Duration::from_secs(60)),
    }
}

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

fn end_of(path: &Path) -> Cursor { file_tail::cursor_at_end(path, &mut budget(1)).unwrap() }

fn read_all(cursor: &Cursor, budget: &mut Budget) -> (Vec<String>, Result<Cursor, TailStop>) {
    let mut records = Vec::new();
    let result = file_tail::read_records(cursor, LIMITS, budget, |record| {
        records.push(String::from_utf8(record.to_vec()).unwrap());
        Visit::Continue
    });
    (records, result)
}

fn stop_of(cursor: &Cursor) -> TailStop { read_all(cursor, &mut budget(1_000)).1.unwrap_err() }

#[test]
fn the_end_of_a_large_file_costs_only_its_new_bytes() {
    let (_directory, path) = file_with(b"");
    let file = File::options().write(true).open(&path).unwrap();
    file.set_len(1_260_000_000).unwrap();
    file.write_all_at(b"\n", 1_259_999_999).unwrap();
    let mut budget = budget(4_096);
    let cursor = file_tail::cursor_at_end(&path, &mut budget).unwrap();
    assert_eq!(budget.reads.used(), 1);

    append(&path, b"{\"text\":\"twenty-nine bytes!\"}\n");
    assert_eq!(fs::metadata(&path).unwrap().len(), 1_260_000_030);
    let (records, result) = read_all(&cursor, &mut budget);
    assert_eq!(records, ["{\"text\":\"twenty-nine bytes!\"}"]);
    assert_eq!(result.unwrap(), end_of(&path));
    // The last byte two times, and the 30 new bytes.
    assert_eq!(budget.reads.used(), 32);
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
fn a_compressed_file_stops() {
    for mark in [&b"\x1f\x8b"[..], &b"\x28\xb5\x2f\xfd"[..]] {
        let (_directory, path) = file_with(b"");
        let cursor = end_of(&path);
        append(&path, mark);
        append(&path, b"rest\n");
        assert!(matches!(stop_of(&cursor), TailStop::Compressed));
    }
}

#[test]
fn a_cursor_inside_a_record_skips_that_record() {
    let (_directory, path) = file_with(b"one\ntw");
    let cursor = end_of(&path);
    let long_rest = "o".repeat(CHUNK_BYTES);
    append(&path, long_rest.as_bytes());

    let (records, result) = read_all(&cursor, &mut budget(u64::MAX));
    assert_eq!(records, [] as [std::string::String; 0]);
    assert_eq!(result.unwrap(), cursor);

    append(&path, b"\nthree\n\nfour\n");
    let (records, result) = read_all(&cursor, &mut budget(u64::MAX));
    assert_eq!(records, ["three", "", "four"]);
    assert_eq!(result.unwrap(), end_of(&path));
}

#[test]
fn a_record_with_no_end_stays_for_the_next_read() {
    let (_directory, path) = file_with(b"");
    let start = end_of(&path);
    append(&path, b"one\ntw");
    let (records, result) = read_all(&start, &mut budget(1_000));
    let cursor = result.unwrap();
    assert_eq!(records, ["one"]);

    append(&path, b"o\n");
    let (records, result) = read_all(&cursor, &mut budget(1_000));
    assert_eq!(records, ["two"]);
    assert_eq!(result.unwrap(), end_of(&path));
}

#[test]
fn a_record_above_the_limit_stops_the_read() {
    let (_directory, path) = file_with(b"");
    let cursor = end_of(&path);
    let limit = "a".repeat(LIMITS.record_bytes);
    append(&path, format!("{limit}\n").as_bytes());
    assert_eq!(read_all(&cursor, &mut budget(1_000)).0, [limit]);

    // A record with no end shows that the read does not wait for one.
    append(&path, "b".repeat(4 * CHUNK_BYTES).as_bytes());
    let mut budget = budget(u64::MAX);
    let (records, result) = read_all(&cursor, &mut budget);
    assert_eq!(records.len(), 1);
    assert!(matches!(result, Err(TailStop::OversizedRecord)));
    assert_eq!(budget.reads.used(), CHUNK_BYTES as u64);
}

#[test]
fn the_visit_and_the_budget_stop_after_a_complete_record() {
    let (_directory, path) = file_with(b"");
    let start = end_of(&path);
    append(&path, b"one\ntwo\n");

    let after_one =
        file_tail::read_records(&start, LIMITS, &mut budget(1_000), |_| Visit::Stop).unwrap();
    assert_eq!(read_all(&after_one, &mut budget(1_000)).0, ["two"]);

    let mut small = budget(6);
    let (records, result) = read_all(&start, &mut small);
    assert_eq!(records, ["one"]);
    assert!(matches!(result, Err(TailStop::Allowance(cursor)) if cursor == after_one));
    assert_eq!(small.reads.used(), 6);

    let mut late = budget(1_000);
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
