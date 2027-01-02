//! Temporary measurements for calls that take more than one second.

#[cfg(debug_assertions)]
use std::env::var_os;
use std::fs::OpenOptions;
use std::io::Read;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::Duration;

use libc::O_NOFOLLOW;
use libc::O_NONBLOCK;
use serde::Serialize;
use serde_json::to_vec;

use crate::constants::MAXIMUM_SLOW_CALL_BYTES;
use crate::constants::RETAINED_SLOW_CALL_BYTES;
use crate::constants::SLOW_CALL_FILE_NAME;
use crate::constants::SLOW_CALL_LIMIT;
use crate::constants::SLOW_CALL_LIMIT_ENVIRONMENT;
use crate::gate_timing;
use crate::gate_timing::CallTime;
use crate::git::FinishedGit;
use crate::git::GIT_PROCESSES;
use crate::git::SCOPE_COMPARISON_MICROSECONDS;
use crate::git::SCOPE_COMPARISONS;
use crate::git::STATUS_MICROSECONDS;
use crate::git::STATUS_PROCESSOR_MICROSECONDS;
use crate::git::STATUS_READS;
use crate::holder_times::HolderReads;
use crate::holder_times::LockTimes;
use crate::ids::RecordedAt;
use crate::ledger;
use crate::pass_times::PassSnapshot;
use crate::pass_times::PassTimes;
use crate::record_times::RECORD_WORK;
use crate::record_times::RecordWork;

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
    #[serde(flatten)]
    finished_git:        FinishedGit,
    #[serde(flatten)]
    pass_times:          PassSnapshot,
    scope_comparisons:   u64,
    scope_comparison_ms: u128,
    scope_git_fallbacks: u64,
    status_reads:        u64,
    status_ms:           u128,
    status_processor_ms: u128,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    holder_reads:        Vec<HolderReads>,
    spawn_lock:          LockTimes,
    #[serde(skip_serializing_if = "RecordWork::absent")]
    record_work:         &'static RecordWork,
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

pub(crate) fn begin() {
    #[cfg(debug_assertions)]
    if var_os(SLOW_CALL_LIMIT_ENVIRONMENT).is_none() {
        return;
    }
    PassTimes::enable();
}

pub(crate) fn record(call: &'static str, elapsed: Duration) {
    if !PassTimes::enabled() {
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
    let finished_git = FinishedGit::snapshot();
    let mut pass_times = PassTimes::snapshot();
    let holder_reads = std::mem::take(&mut pass_times.holder_reads);
    let record = SlowCall {
        ended_at,
        call,
        time,
        holders: counts.map(|counts| counts.holders),
        reserved_files: counts.map(|counts| counts.reserved_files),
        git_processes: GIT_PROCESSES.load(Ordering::Relaxed),
        scope_git_fallbacks: finished_git.scope_git_fallbacks(),
        finished_git,
        pass_times,
        holder_reads,
        spawn_lock: LockTimes::snapshot(),
        record_work: &RECORD_WORK,
        scope_comparisons: SCOPE_COMPARISONS.load(Ordering::Relaxed),
        scope_comparison_ms: milliseconds(SCOPE_COMPARISON_MICROSECONDS.load(Ordering::Relaxed)),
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
    append_with(directory, line, ledger::publication::publish_bytes);
}

fn append_with(directory: &Path, line: &[u8], publish: impl FnOnce(&Path, &[u8])) {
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
    // `publish_bytes` can lose lines from parallel calls to `append`.
    publish(&path, &replacement);
}

fn newest_lines(bytes: &[u8]) -> &[u8] {
    let Some(last) = bytes.iter().rposition(|&byte| byte == b'\n') else {
        return &[];
    };
    let complete = &bytes[..=last];
    let half = usize::try_from(RETAINED_SLOW_CALL_BYTES).unwrap_or(usize::MAX);
    if complete.len() <= half {
        return complete;
    }
    // `tail` includes the preceding byte so a newline there preserves the first complete line.
    let tail = &complete[last - half..];
    tail.splitn(2, |&byte| byte == b'\n')
        .nth(1)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::sync::Barrier;
    use std::thread;
    use std::time::Instant;

    use rustix::time::ClockId;
    use rustix::time::clock_gettime;
    use tempfile::tempdir;

    use super::*;
    use crate::pass_times::DecisionTime;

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
        PassTimes::enable();
        drop(DecisionTime::start());
        let saved = serde_json::to_value(PassTimes::snapshot())?;
        assert_eq!(saved["passes"][0]["reason"], "First");
        record(Duration::ZERO);
        assert!(!path.exists());
        record(SLOW_CALL_LIMIT);
        assert!(!path.exists());
        record(SLOW_CALL_LIMIT + Duration::from_nanos(1));
        let line = fs::read_to_string(path)?;
        assert_eq!(line.lines().count(), 1);
        assert!(line.ends_with('\n'));
        Ok(())
    }

    fn assert_file_bytes(actual: &[u8], expected: &[u8]) {
        assert!(
            actual == expected,
            "actual length {}, expected length {}",
            actual.len(),
            expected.len()
        );
    }

    #[test]
    fn an_exact_fit_fills_the_file_then_the_next_write_keeps_half() -> Result<(), Box<dyn Error>> {
        let directory = tempdir()?;
        let path = directory.path().join(SLOW_CALL_FILE_NAME);
        let maximum = usize::try_from(MAXIMUM_SLOW_CALL_BYTES)?;
        let half = usize::try_from(RETAINED_SLOW_CALL_BYTES)?;
        let line = b"[2]\n";
        let next = b"[]\n";
        let measure = |bytes: &[u8]| -> Result<_, Box<dyn Error>> {
            let root = directory.path();
            let processor = clock_gettime(ClockId::ThreadCPUTime);
            let wall = Instant::now();
            append(root, bytes);
            let elapsed = wall.elapsed();
            let used = Duration::try_from(clock_gettime(ClockId::ThreadCPUTime) - processor)?;
            Ok((used.as_micros(), elapsed.as_micros()))
        };
        for boundary in ["0\n", "123\n"] {
            let mut expected = b"0\n".repeat((half - 2) / 2);
            expected.extend_from_slice(boundary.as_bytes());
            let start = expected.len();
            expected.extend(b"1\n".repeat((maximum - start - line.len()) / 2));
            fs::write(&path, &expected)?;
            let (line_cpu, line_elapsed) = measure(line)?;
            expected.extend_from_slice(line);
            assert_file_bytes(&fs::read(&path)?, &expected);
            let (cut_cpu, cut_elapsed) = measure(next)?;
            println!(
                "One line = {line_cpu} µs processor, {line_elapsed} µs elapsed; \
                 cut of a full file = {cut_cpu} µs processor, {cut_elapsed} µs elapsed"
            );
            assert_file_bytes(&fs::read(&path)?, &[&expected[start..], next].concat());
        }
        assert_eq!(newest_lines(b"{}\n[1"), b"{}\n");
        assert_eq!(newest_lines(b"[1"), b"");
        let mut oversized = vec![b'1'; half];
        oversized.push(b'\n');
        assert_file_bytes(newest_lines(&oversized), b"");
        Ok(())
    }

    fn write_full_record(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
        let full = b"0\n".repeat(usize::try_from(MAXIMUM_SLOW_CALL_BYTES)? / 2);
        fs::write(path, &full)?;
        Ok(full)
    }

    #[test]
    fn parallel_replacements_keep_complete_lines() -> Result<(), Box<dyn Error>> {
        let directory = tempdir()?;
        let path = directory.path().join(SLOW_CALL_FILE_NAME);
        let full = write_full_record(&path)?;
        let ready = Barrier::new(2);
        let root = directory.path();
        thread::scope(|scope| {
            for line in [b"1\n", b"2\n"] {
                let ready = &ready;
                scope.spawn(move || {
                    append_with(root, line, |path, replacement| {
                        // Both calls must read the full file before either replaces it.
                        ready.wait();
                        ledger::publication::publish_bytes(path, replacement);
                    });
                });
            }
        });
        let bytes = fs::read(path)?;
        let retained = &full[..usize::try_from(RETAINED_SLOW_CALL_BYTES)?];
        let added = bytes
            .strip_prefix(retained)
            .ok_or("missing retained lines")?;
        assert!(matches!(added, b"1\n" | b"2\n"));
        Ok(())
    }

    #[test]
    fn a_failed_replacement_keeps_the_old_record() -> Result<(), Box<dyn Error>> {
        let directory = tempdir()?;
        let root = directory.path();
        let path = root.join(SLOW_CALL_FILE_NAME);
        let full = write_full_record(&path)?;
        let temporary = root.join("missing").join("record.tmp");
        let mut attempted = false;
        append_with(root, b"1\n", |destination, replacement| {
            attempted = true;
            assert_eq!(destination, path);
            ledger::publication::publish_bytes_via(destination, &temporary, replacement);
        });
        assert!(attempted);
        assert_file_bytes(&fs::read(&path)?, &full);
        assert_eq!(fs::read_dir(root)?.count(), 1);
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
            assert_file_bytes(&fs::read(&target)?, &bytes);
        }
        Ok(())
    }
}
