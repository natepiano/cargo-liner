//! Temporary measurements for calls that take more than two seconds.

#[cfg(debug_assertions)]
use std::env::var_os;
use std::fs::OpenOptions;
use std::io::Read;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;
use std::time::Duration;

use libc::O_NOFOLLOW;
use libc::O_NONBLOCK;
use serde::Serialize;
use serde_json::to_vec;

use crate::constants::MAXIMUM_SLOW_CALL_BYTES;
use crate::constants::SLOW_CALL_FILE_NAME;
use crate::constants::SLOW_CALL_LIMIT;
use crate::constants::SLOW_CALL_LIMIT_ENVIRONMENT;
use crate::gate_timing;
use crate::gate_timing::CallTime;
use crate::git::GIT_MICROSECONDS;
use crate::git::GIT_PROCESSES;
use crate::git::SLOWEST_GIT;
use crate::git::STATUS_MICROSECONDS;
use crate::git::STATUS_PROCESSOR_MICROSECONDS;
use crate::git::STATUS_READS;
use crate::git::SlowestGit;
use crate::ids::RecordedAt;
use crate::ledger;

static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
static RESERVATIONS: OnceLock<ReservationCounts> = OnceLock::new();

struct ReservationCounts {
    holders:        usize,
    reserved_files: usize,
}

#[derive(Serialize)]
struct SlowCall {
    ended_at:            RecordedAt,
    call:                &'static str,
    #[serde(flatten)]
    time:                CallTime,
    holders:             Option<usize>,
    reserved_files:      Option<usize>,
    git_processes:       u64,
    git_ms:              u128,
    slowest_git:         SlowestGit,
    status_reads:        u64,
    status_ms:           u128,
    status_processor_ms: u128,
}

pub(crate) fn remember_directory(directory: &Path) {
    DIRECTORY.get_or_init(|| directory.to_owned());
}

pub(crate) fn remember_reservations(holders: usize, reserved_files: usize) {
    let _ = RESERVATIONS.set(ReservationCounts {
        holders,
        reserved_files,
    });
}

pub(crate) fn record(call: &'static str, elapsed: Duration) {
    #[cfg(debug_assertions)]
    if var_os(SLOW_CALL_LIMIT_ENVIRONMENT).is_none() {
        return;
    }
    let Some(directory) = DIRECTORY.get() else {
        return;
    };
    record_if_slow(
        directory,
        call,
        elapsed,
        ledger::shortened_by_environment(SLOW_CALL_LIMIT_ENVIRONMENT, SLOW_CALL_LIMIT),
        gate_timing::call_time,
    );
}

fn record_if_slow(
    directory: &Path,
    call: &'static str,
    elapsed: Duration,
    limit: Duration,
    measure: impl FnOnce() -> Option<CallTime>,
) {
    if elapsed <= limit {
        return;
    }
    let ended_at = RecordedAt::now();
    let Some(time) = measure() else { return };
    let milliseconds = |microseconds| Duration::from_micros(microseconds).as_millis();
    let counts = RESERVATIONS.get();
    let slowest_git = SLOWEST_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let record = SlowCall {
        ended_at,
        call,
        time,
        holders: counts.map(|counts| counts.holders),
        reserved_files: counts.map(|counts| counts.reserved_files),
        git_processes: GIT_PROCESSES.load(Ordering::Relaxed),
        git_ms: milliseconds(GIT_MICROSECONDS.load(Ordering::Relaxed)),
        slowest_git,
        status_reads: STATUS_READS.load(Ordering::Relaxed),
        status_ms: milliseconds(STATUS_MICROSECONDS.load(Ordering::Relaxed)),
        status_processor_ms: milliseconds(STATUS_PROCESSOR_MICROSECONDS.load(Ordering::Relaxed)),
    };
    let Ok(mut line) = to_vec(&record) else {
        return;
    };
    line.push(b'\n');
    append(directory, &line);
}

fn append(directory: &Path, line: &[u8]) {
    let path = directory.join(SLOW_CALL_FILE_NAME);
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(&path)
    else {
        return;
    };
    let Ok(metadata) = file.metadata() else {
        return;
    };
    if !metadata.is_file() {
        return;
    }
    if metadata.len().saturating_add(line.len() as u64) <= MAXIMUM_SLOW_CALL_BYTES {
        let _ = file.write(line);
        return;
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return;
    }
    let replacement = [newest_lines(&bytes), line].concat();
    // Replacement can lose a line from a parallel call.
    ledger::publication::publish_bytes(&path, &replacement);
}

fn newest_lines(bytes: &[u8]) -> &[u8] {
    let Some(last) = bytes.iter().rposition(|&byte| byte == b'\n') else {
        return &[];
    };
    let complete = &bytes[..=last];
    let half = usize::try_from(MAXIMUM_SLOW_CALL_BYTES / 2).unwrap_or(usize::MAX);
    if complete.len() <= half {
        return complete;
    }
    // Start one byte before the cutoff to keep a line that fits exactly.
    let tail = &complete[last - half..];
    tail.splitn(2, |&byte| byte == b'\n')
        .nth(1)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn only_a_call_above_the_limit_creates_a_line() -> Result<(), Box<dyn Error>> {
        let directory = tempdir()?;
        let path = directory.path().join(SLOW_CALL_FILE_NAME);
        let record = |elapsed: Duration| {
            record_if_slow(directory.path(), "board", elapsed, SLOW_CALL_LIMIT, || {
                Some(CallTime {
                    ms:           elapsed.as_millis(),
                    processor_ms: Some(1),
                    steps:        Vec::new(),
                })
            });
        };
        record(SLOW_CALL_LIMIT);
        assert!(!path.exists());
        record(SLOW_CALL_LIMIT + Duration::from_nanos(1));
        let line = fs::read_to_string(path)?;
        assert_eq!(line.lines().count(), 1);
        assert!(line.ends_with('\n'));
        Ok(())
    }

    #[test]
    fn an_exact_fit_fills_the_file_then_the_next_write_keeps_half() -> Result<(), Box<dyn Error>> {
        let directory = tempdir()?;
        let path = directory.path().join(SLOW_CALL_FILE_NAME);
        let half = usize::try_from(MAXIMUM_SLOW_CALL_BYTES / 2)?;
        let line = b"[2]\n";
        let next = b"[]\n";
        for boundary in ["0\n", "123\n"] {
            let mut expected = b"0\n".repeat((half - 2) / 2);
            expected.extend_from_slice(boundary.as_bytes());
            let start = expected.len();
            expected.extend(b"1\n".repeat((2 * half - start - line.len()) / 2));
            fs::write(&path, &expected)?;
            append(directory.path(), line);
            expected.extend_from_slice(line);
            assert_eq!(fs::read(&path)?, expected);
            append(directory.path(), next);
            assert_eq!(fs::read(&path)?, [&expected[start..], next].concat());
        }
        assert_eq!(newest_lines(b"{}\n[1"), b"{}\n");
        assert!(newest_lines(b"[1").is_empty());
        let mut oversized = vec![b'1'; half];
        oversized.push(b'\n');
        assert!(newest_lines(&oversized).is_empty());
        Ok(())
    }

    #[test]
    fn a_symbolic_link_preserves_the_target_and_the_link() -> Result<(), Box<dyn Error>> {
        let directory = tempdir()?;
        let path = directory.path().join(SLOW_CALL_FILE_NAME);
        let target = directory.path().join("target");
        std::os::unix::fs::symlink(&target, &path)?;
        for size in [0, MAXIMUM_SLOW_CALL_BYTES] {
            let bytes = vec![b'x'; usize::try_from(size)?];
            fs::write(&target, &bytes)?;
            append(directory.path(), b"{}\n");
            assert_eq!(fs::read_link(&path)?, target);
            assert_eq!(fs::read(&target)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn the_longest_git_process_wins_in_either_order() -> Result<(), Box<dyn Error>> {
        let processes = [("config", 1), ("log", 2), ("merge-tree", 3)];
        let mut reverse = processes;
        reverse.reverse();
        for order in [processes, reverse] {
            let mut slowest = SlowestGit::NoProcess;
            assert_eq!(serde_json::to_value(&slowest)?, serde_json::Value::Null);
            for (operation, ms) in order {
                slowest.record(operation, Duration::from_millis(ms));
            }
            assert_eq!(
                serde_json::to_value(slowest)?,
                serde_json::json!({"operation": "merge-tree", "ms": 3})
            );
        }
        Ok(())
    }
}
