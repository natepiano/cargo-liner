//! Without a record, `PostToolUse` repeats standing alerts after each Bash call.
//! A reader is one context that receives hook output. Each context needs its own record.
//! A subagent shares its parent's `session_id` and has its own `agent_id` and context.
//!
//! The record is disposable. A missing, unreadable or foreign record counts as empty.
//! A failed write can cause a repeat. Each warning expires 24 hours after its first statement.
//! The hook also removes records that nobody wrote for 24 hours.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;

use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use super::constants::QUIET_NOTE_FILE_PREFIX;
use super::constants::READER_FILE_SUFFIX;
use super::constants::REPOSITORY_RECORD_NAME;
use super::constants::TOLD_RECORD_FILE_PREFIX;
use super::process_binding::HarnessSessionIdentityAvailability;
use crate::constants::SLOW_CALL_FILE_NAME;
use crate::git::FAILED_MERGES_FILE;
use crate::git::OLD_SAVED_MERGES_FILE;
use crate::git::SAVED_MERGES_FILE;
use crate::ledger::FINISHED_HISTORY_RETENTION;
use crate::ledger::WorktreeContext;
use crate::ledger::publication;
use crate::session;
use crate::session::HarnessSessionId;
use crate::told_incursion::ToldIncursions;

const TEMPORARY_FILE_SUFFIX: &str = ".tmp";
/// How long a record may go unwritten before `SessionStart` removes it.
const TOLD_RECORD_RETENTION: Duration = FINISHED_HISTORY_RETENTION;
/// The FNV-1a 64-bit offset basis the record file name starts from.
const FNV_OFFSET_BASIS: u64 = 14_695_981_039_346_656_037;
/// The FNV-1a 64-bit prime.
const FNV_PRIME: u64 = 1_099_511_628_211;

/// Which agent of one harness session reads a hook response.
enum HookReaderAgent {
    /// The session's main agent, whose payloads carry no `agent_id`.
    Main,
    /// One subagent, named by its payload's `agent_id`.
    Subagent { agent_id: String },
}

/// One context hook responses are published into.
pub(super) struct HookReader {
    harness_session_id: HarnessSessionId,
    agent:              HookReaderAgent,
}

/// What remains of one response's detail once the lines its reader was told are dropped.
pub(crate) enum UntoldDetail {
    /// Every line was stated to this reader before.
    NothingNew,
    /// These lines are new to this reader, in the order the response stated them.
    Untold(UntoldLines),
}

/// The position of the first new line distinguishes the primary notice from later maintenance.
pub(crate) struct UntoldLines {
    pub(crate) first_line: usize,
    pub(super) text:       String,
}

impl UntoldLines {
    fn all(detail: &str) -> Self {
        Self {
            first_line: 0,
            text:       detail.to_owned(),
        }
    }
}

/// The lines of one notice with a verified prefix of mismatch warnings.
struct NoticeDetail<'a> {
    text:                &'a str,
    lines:               Vec<(usize, &'a str)>,
    first_ordinary_line: usize,
}

impl<'a> NoticeDetail<'a> {
    fn new(text: &'a str, warnings: &'a [String]) -> Self {
        let mut rest = text;
        let mut lines = Vec::new();
        let mut first_ordinary_line = 0;
        // A folder name can span several physical lines. Keep each warning whole.
        for warning in warnings {
            let Some(tail) = rest
                .strip_prefix(warning.as_str())
                .filter(|tail| !warning.is_empty() && (tail.is_empty() || tail.starts_with('\n')))
            else {
                // A different rendering must never hide part of the notice.
                lines.clear();
                first_ordinary_line = 0;
                rest = text;
                break;
            };
            lines.push((first_ordinary_line, warning.as_str()));
            first_ordinary_line += warning.split('\n').count();
            rest = tail.strip_prefix('\n').unwrap_or(tail);
        }
        lines.extend(
            rest.split('\n')
                .enumerate()
                .filter(|(_, line)| !line.is_empty())
                .map(|(index, line)| (first_ordinary_line + index, line)),
        );
        Self {
            text,
            lines,
            first_ordinary_line,
        }
    }
}

/// The file form of one reader's record, or of the record of the repository.
///
/// The file name is a hash of the reader, so the reader is stored beside its lines: a record
/// whose stored reader differs belongs to another reader and counts as nothing told.
#[derive(Deserialize, Serialize)]
struct ToldRecordFile {
    /// The record of the repository belongs to no session.
    harness_session_id: Option<String>,
    agent_id:           Option<String>,
    lines:              BTreeSet<String>,
    /// Each line expires even when other notices keep this reader's file active.
    #[serde(default)]
    stated_at:          BTreeMap<String, SystemTime>,
    /// The lines that survive a session start.
    #[serde(default)]
    mismatch_warnings:  BTreeSet<String>,
    /// The facts of each incursion line in `lines`.
    #[serde(default)]
    incursions:         ToldIncursions,
}

impl ToldRecordFile {
    fn empty(harness_session_id: Option<String>, agent_id: Option<String>) -> Self {
        Self {
            harness_session_id,
            agent_id,
            lines: BTreeSet::new(),
            stated_at: BTreeMap::new(),
            mismatch_warnings: BTreeSet::new(),
            incursions: ToldIncursions::default(),
        }
    }

    /// Read a record, taking a missing, unreadable or foreign one as `empty`.
    fn read(record_path: &Path, empty: Self) -> Self {
        fs::read(record_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|stored| {
                stored.harness_session_id == empty.harness_session_id
                    && stored.agent_id == empty.agent_id
            })
            .unwrap_or(empty)
    }

    /// Read a record without the lines that are older than [`TOLD_RECORD_RETENTION`].
    fn read_unexpired(record_path: &Path, empty: Self, now: SystemTime) -> Self {
        let mut told_record_file = Self::read(record_path, empty);
        let legacy_time = fs::metadata(record_path)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(now);
        told_record_file.lines.retain(|line| {
            let at = told_record_file
                .stated_at
                .entry(line.clone())
                .or_insert(legacy_time);
            now.duration_since(*at)
                .map_or(true, |elapsed| elapsed <= TOLD_RECORD_RETENTION)
        });
        told_record_file
            .stated_at
            .retain(|line, _| told_record_file.lines.contains(line));
        told_record_file
            .mismatch_warnings
            .retain(|line| told_record_file.lines.contains(line));
        told_record_file
            .incursions
            .retain_lines(&told_record_file.lines);
        told_record_file
    }

    fn record_line(&mut self, line: String, now: SystemTime) {
        self.lines.insert(line.clone());
        self.stated_at.insert(line, now);
    }

    /// Drop the lines of `detail` that the record at `record_path` has, and record the rest.
    fn tell_once(
        ledger_directory: &Path,
        record_path: &Path,
        empty: Self,
        detail: NoticeDetail<'_>,
        told_incursions: &ToldIncursions,
    ) -> UntoldDetail {
        if detail.lines.is_empty() {
            return UntoldDetail::Untold(UntoldLines::all(detail.text));
        }
        let now = SystemTime::now();
        remove_stale_records(ledger_directory, now);
        let mut told_record_file = Self::read_unexpired(record_path, empty, now);
        let untold_lines = detail
            .lines
            .into_iter()
            .filter(|(_, line)| !told_record_file.lines.contains(*line))
            .collect::<Vec<_>>();
        let Some(&(first_line, _)) = untold_lines.first() else {
            return UntoldDetail::NothingNew;
        };
        let mut text = String::new();
        for (position, line) in &untold_lines {
            if *position < detail.first_ordinary_line {
                told_record_file
                    .mismatch_warnings
                    .insert((*line).to_owned());
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
            told_record_file.record_line((*line).to_owned(), now);
        }
        told_record_file
            .incursions
            .update(told_incursions, &told_record_file.lines);
        publication::publish_record(record_path, &told_record_file);
        UntoldDetail::Untold(UntoldLines { first_line, text })
    }
}

/// Drop the lines of `detail` that this repository was already told, and record the rest.
///
/// This record is for a line that one agent must act on. It is not for each reader.
pub(crate) fn tell_repository_once(ledger_directory: &Path, detail: &str) -> UntoldDetail {
    ToldRecordFile::tell_once(
        ledger_directory,
        &repository_record_path(ledger_directory),
        ToldRecordFile::empty(None, None),
        NoticeDetail::new(detail, &[]),
        &ToldIncursions::default(),
    )
}

/// Record the new lines of all visible caller alerts in one write.
pub(crate) fn retain_untold_files<T>(
    ledger_directory: &Path,
    retain: impl FnOnce(&BTreeSet<String>, &mut BTreeSet<String>) -> T,
) -> T {
    let path = repository_record_path(ledger_directory);
    let now = SystemTime::now();
    remove_stale_records(ledger_directory, now);
    let mut record = ToldRecordFile::read_unexpired(&path, ToldRecordFile::empty(None, None), now);
    let mut added = BTreeSet::new();
    let answer = retain(&record.lines, &mut added);
    if !added.is_empty() {
        for line in added {
            record.record_line(line, now);
        }
        publication::publish_record(&path, &record);
    }
    answer
}

/// Read the current repository lines without recording a request.
pub(crate) fn repository_lines(ledger_directory: &Path) -> BTreeSet<String> {
    ToldRecordFile::read_unexpired(
        &repository_record_path(ledger_directory),
        ToldRecordFile::empty(None, None),
        SystemTime::now(),
    )
    .lines
}

fn repository_record_path(ledger_directory: &Path) -> PathBuf {
    ledger_directory.join(format!(
        "{TOLD_RECORD_FILE_PREFIX}{REPOSITORY_RECORD_NAME}{READER_FILE_SUFFIX}"
    ))
}

impl HookReader {
    /// The reader one payload names.
    ///
    /// An `agent_id` is held to the bound a session id is held to. An absent or unusable one
    /// names the main agent, the reader every payload without a usable subagent belongs to.
    pub(super) fn for_payload(
        harness_session_id: HarnessSessionId,
        agent_id: Option<&str>,
    ) -> Self {
        let agent = agent_id
            .filter(|agent_id| session::validate_harness_identifier(agent_id).is_ok())
            .map_or(HookReaderAgent::Main, |agent_id| {
                HookReaderAgent::Subagent {
                    agent_id: agent_id.to_owned(),
                }
            });
        Self {
            harness_session_id,
            agent,
        }
    }

    /// The harness session this reader belongs to.
    pub(super) const fn harness_session_id(&self) -> &HarnessSessionId { &self.harness_session_id }

    /// Drop the lines of `detail` this reader was already told, and record the rest as told.
    ///
    /// `told_incursions` gives the facts of the incursion lines. The record keeps them with the
    /// lines.
    ///
    /// A line is the unit because a notice states each standing alert on a line of its own, and
    /// a line whose facts change — a new incident, new commits, new paths — is new text. The
    /// record lives in the ledger directory of the repository this process has entered; with
    /// no such repository there is nothing to record against, and `detail` is stated whole.
    pub(super) fn tell_once(
        &self,
        detail: &str,
        told_incursions: &ToldIncursions,
        mismatch_warnings: &[String],
    ) -> UntoldDetail {
        current_ledger_directory().map_or_else(
            || UntoldDetail::Untold(UntoldLines::all(detail)),
            |ledger_directory| {
                self.tell_once_in(
                    &ledger_directory,
                    detail,
                    told_incursions,
                    mismatch_warnings,
                )
            },
        )
    }

    fn tell_once_in(
        &self,
        ledger_directory: &Path,
        detail: &str,
        told_incursions: &ToldIncursions,
        mismatch_warnings: &[String],
    ) -> UntoldDetail {
        ToldRecordFile::tell_once(
            ledger_directory,
            &self.told_record_path(ledger_directory),
            self.empty_record(),
            NoticeDetail::new(detail, mismatch_warnings),
            told_incursions,
        )
    }

    fn forget_for_start(&self, ledger_directory: &Path) {
        let path = self.told_record_path(ledger_directory);
        let mut record =
            ToldRecordFile::read_unexpired(&path, self.empty_record(), SystemTime::now());
        // A failed write must not leave an old stop in the record.
        drop(fs::remove_file(&path));
        if record.mismatch_warnings.is_empty() {
            return;
        }
        record.lines.clone_from(&record.mismatch_warnings);
        record
            .stated_at
            .retain(|line, _| record.lines.contains(line));
        record.incursions = ToldIncursions::default();
        publication::publish_record(&path, &record);
    }

    /// The incursions that this reader was told within [`TOLD_RECORD_RETENTION`].
    pub(super) fn told_incursions(&self) -> ToldIncursions {
        current_ledger_directory().map_or_else(ToldIncursions::default, |ledger_directory| {
            ToldRecordFile::read_unexpired(
                &self.told_record_path(&ledger_directory),
                self.empty_record(),
                SystemTime::now(),
            )
            .incursions
        })
    }

    /// The file that lists the lines this reader was told.
    pub(super) fn told_record_path(&self, ledger_directory: &Path) -> PathBuf {
        self.file_path(ledger_directory, TOLD_RECORD_FILE_PREFIX)
    }

    /// The file that remembers this reader's last quiet answer.
    pub(super) fn quiet_note_path(&self, ledger_directory: &Path) -> PathBuf {
        self.file_path(ledger_directory, QUIET_NOTE_FILE_PREFIX)
    }

    /// The bytes that tell this reader from every other one.
    pub(super) fn identity(&self) -> Vec<u8> {
        let mut identity = self.harness_session_id.as_str().as_bytes().to_vec();
        identity.push(0);
        if let HookReaderAgent::Subagent { agent_id } = &self.agent {
            identity.extend_from_slice(agent_id.as_bytes());
        }
        identity
    }

    fn file_path(&self, ledger_directory: &Path, prefix: &str) -> PathBuf {
        let fingerprint = self
            .identity()
            .iter()
            .fold(FNV_OFFSET_BASIS, |fingerprint, byte| {
                (fingerprint ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
            });
        ledger_directory.join(format!("{prefix}{fingerprint:016x}{READER_FILE_SUFFIX}"))
    }

    /// The record of this reader before it was told a line.
    fn empty_record(&self) -> ToldRecordFile {
        ToldRecordFile::empty(
            Some(self.harness_session_id.as_str().to_owned()),
            match &self.agent {
                HookReaderAgent::Main => None,
                HookReaderAgent::Subagent { agent_id } => Some(agent_id.clone()),
            },
        )
    }
}

/// `SessionStart` runs only for the main agent at startup, resume, clear, compaction and fork.
/// Keep unexpired mismatch warnings with their original times.
/// Forget other lines because the main agent can lose them when its context changes.
/// No event marks a new subagent context. Only the sweep for expired records affects subagents.
pub(super) fn forget_for_opening_session(
    harness_session_identity_availability: &HarnessSessionIdentityAvailability,
) {
    let Some(ledger_directory) = current_ledger_directory() else {
        return;
    };
    if let HarnessSessionIdentityAvailability::Available(harness_session_id) =
        harness_session_identity_availability
    {
        let main_hook_reader = HookReader {
            harness_session_id: harness_session_id.clone(),
            agent:              HookReaderAgent::Main,
        };
        main_hook_reader.forget_for_start(&ledger_directory);
    }
    remove_stale_records(&ledger_directory, SystemTime::now());
}

/// The ledger directory of the repository this process has entered, when there is one.
fn current_ledger_directory() -> Option<PathBuf> {
    std::env::current_dir()
        .ok()
        .and_then(|directory| WorktreeContext::discover(&directory).ok())
        .map(|worktree_context| worktree_context.ledger_directory())
}

/// Remove stale [`HookReader`] records, both saved merge files and [`FAILED_MERGES_FILE`].
/// Remove their temporary files after the same [`TOLD_RECORD_RETENTION`] interval.
/// For [`SLOW_CALL_FILE_NAME`], remove only stale temporary files.
fn remove_stale_records(ledger_directory: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(ledger_directory) else {
        return;
    };
    for entry in entries.flatten() {
        let expiring_file = entry.file_name().to_str().is_some_and(|name| {
            name.starts_with(TOLD_RECORD_FILE_PREFIX)
                || name.starts_with(QUIET_NOTE_FILE_PREFIX)
                || name.starts_with(OLD_SAVED_MERGES_FILE)
                || name.starts_with(SAVED_MERGES_FILE)
                || name.starts_with(FAILED_MERGES_FILE)
                || name
                    .strip_prefix(SLOW_CALL_FILE_NAME)
                    .and_then(|suffix| suffix.strip_prefix('.'))
                    .and_then(|suffix| suffix.strip_suffix(TEMPORARY_FILE_SUFFIX))
                    .is_some_and(|id| Uuid::parse_str(id).is_ok())
        });
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > TOLD_RECORD_RETENTION);
        if expiring_file && stale {
            std::mem::drop(fs::remove_file(entry.path()));
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "tests should panic on unexpected values"
    )]

    use std::collections::BTreeMap;
    use std::collections::BTreeSet;
    use std::fs;
    use std::fs::File;
    use std::slice;
    use std::time::Duration;
    use std::time::SystemTime;

    use serde::Deserialize;
    use serde::Serialize;
    use tempfile::TempDir;
    use uuid::Uuid;

    use super::FAILED_MERGES_FILE;
    use super::HookReader;
    use super::OLD_SAVED_MERGES_FILE;
    use super::QUIET_NOTE_FILE_PREFIX;
    use super::READER_FILE_SUFFIX;
    use super::SAVED_MERGES_FILE;
    use super::SLOW_CALL_FILE_NAME;
    use super::TEMPORARY_FILE_SUFFIX;
    use super::TOLD_RECORD_RETENTION;
    use super::ToldRecordFile;
    use super::UntoldDetail;
    use super::remove_stale_records;
    use super::repository_record_path;
    use super::tell_repository_once;
    use crate::ids::ReservationId;
    use crate::ledger::ForeignReservationIdSet;
    use crate::ledger::IncursionIncidentId;
    use crate::ledger::IncursionPathSet;
    use crate::ledger::publication;
    use crate::session::HarnessSessionId;
    use crate::told_incursion::ToldIncursion;
    use crate::told_incursion::ToldIncursions;

    fn reader(agent_id: Option<&str>) -> HookReader {
        HookReader::for_payload(
            "told-record-session"
                .parse::<HarnessSessionId>()
                .expect("the session id should be valid"),
            agent_id,
        )
    }

    fn untold(reader: &HookReader, ledger_directory: &TempDir, detail: &str) -> Option<String> {
        match reader.tell_once_in(
            ledger_directory.path(),
            detail,
            &ToldIncursions::default(),
            &[],
        ) {
            UntoldDetail::NothingNew => None,
            UntoldDetail::Untold(untold) => Some(untold.text),
        }
    }

    #[test]
    fn a_line_is_told_once_and_a_new_line_is_told_alone() {
        let ledger_directory = TempDir::new().expect("a scratch ledger directory");
        let main_hook_reader = reader(None);

        assert_eq!(
            untold(&main_hook_reader, &ledger_directory, "standing\nwidened"),
            Some("standing\nwidened".to_owned())
        );
        assert_eq!(
            untold(&main_hook_reader, &ledger_directory, "standing\nwidened"),
            None
        );
        assert_eq!(
            untold(&main_hook_reader, &ledger_directory, "standing\nchanged"),
            Some("changed".to_owned())
        );
    }

    #[test]
    fn a_new_maintenance_line_keeps_its_position_after_a_repeated_warning() {
        let directory = TempDir::new().expect("a scratch ledger directory");
        let main = reader(None);
        let warning = "mismatch\nchanged files";
        assert_eq!(untold(&main, &directory, warning).as_deref(), Some(warning));
        let detail = format!("{warning}\nmaintenance");
        assert!(matches!(
            main.tell_once_in(directory.path(), &detail, &ToldIncursions::default(), &[]),
            UntoldDetail::Untold(lines) if lines.first_line == 2 && lines.text == "maintenance"
        ));

        let warnings = [
            "mismatch in first\nsecond".to_owned(),
            "unclaimed file".to_owned(),
        ];
        let warning = warnings.join("\n");
        let tell = |detail: &str| {
            main.tell_once_in(
                directory.path(),
                detail,
                &ToldIncursions::default(),
                &warnings,
            )
        };
        assert!(matches!(
            tell(&warning),
            UntoldDetail::Untold(lines) if lines.text == warning
        ));
        main.forget_for_start(directory.path());
        assert!(matches!(
            tell(&format!("{warning}\nmaintenance")),
            UntoldDetail::Untold(lines) if lines.first_line == 3 && lines.text == "maintenance"
        ));
    }

    #[test]
    fn each_agent_of_one_session_is_told_separately() {
        let ledger_directory = TempDir::new().expect("a scratch ledger directory");

        for agent_id in [None, Some("first-subagent"), Some("second-subagent")] {
            let agent = reader(agent_id);
            assert_eq!(
                untold(&agent, &ledger_directory, "standing"),
                Some("standing".to_owned()),
                "{agent_id:?} should be told the line once"
            );
            assert_eq!(untold(&agent, &ledger_directory, "standing"), None);
        }
    }

    #[test]
    fn an_unusable_agent_id_reads_as_the_main_agent() {
        let ledger_directory = TempDir::new().expect("a scratch ledger directory");
        let main_hook_reader = reader(None);
        assert_eq!(
            untold(&main_hook_reader, &ledger_directory, "standing"),
            Some("standing".to_owned())
        );

        for unusable in [
            "",
            "agent\u{0007}",
            &"a".repeat(HarnessSessionId::MAXIMUM_CHARACTERS + 1),
        ] {
            assert_eq!(
                untold(&reader(Some(unusable)), &ledger_directory, "standing"),
                None
            );
        }
    }

    #[test]
    fn a_blank_detail_is_stated_as_it_is() {
        let ledger_directory = TempDir::new().expect("a scratch ledger directory");
        let main_hook_reader = reader(None);

        for _ in 0..2 {
            assert_eq!(
                untold(&main_hook_reader, &ledger_directory, ""),
                Some(String::new())
            );
        }
    }

    #[test]
    fn an_unreadable_record_reads_as_nothing_told() {
        let ledger_directory = TempDir::new().expect("a scratch ledger directory");
        let main_hook_reader = reader(None);
        fs::write(
            main_hook_reader.told_record_path(ledger_directory.path()),
            b"not a record",
        )
        .expect("the damaged record should be written");

        assert_eq!(
            untold(&main_hook_reader, &ledger_directory, "standing"),
            Some("standing".to_owned())
        );
        assert_eq!(
            untold(&main_hook_reader, &ledger_directory, "standing"),
            None
        );
    }

    #[test]
    fn active_reader_expires_old_notice_lines_without_forgetting_recent_ones() {
        let directory = TempDir::new().expect("scratch ledger");
        let main_hook_reader = reader(None);
        assert!(untold(&main_hook_reader, &directory, "old\nrecent").is_some());
        let path = main_hook_reader.told_record_path(directory.path());
        let mut told_record_file = ToldRecordFile::read(&path, main_hook_reader.empty_record());
        told_record_file.stated_at.insert(
            "old".to_owned(),
            SystemTime::now() - TOLD_RECORD_RETENTION - Duration::from_secs(1),
        );
        publication::publish_record(&path, &told_record_file);
        assert_eq!(
            ToldRecordFile::read_unexpired(
                &path,
                main_hook_reader.empty_record(),
                SystemTime::now()
            )
            .lines,
            ["recent".to_owned()].into()
        );
        assert_eq!(
            untold(&main_hook_reader, &directory, "old\nrecent"),
            Some("old".to_owned()),
            "a continuously active reader still expires yesterday's notices"
        );
        assert_eq!(untold(&main_hook_reader, &directory, "old\nrecent"), None);
    }

    #[test]
    fn a_start_does_not_extend_the_day_of_a_mismatch_warning() {
        let directory = TempDir::new().expect("scratch ledger");
        let main = reader(None);
        let path = main.told_record_path(directory.path());
        let warn = || {
            main.tell_once_in(
                directory.path(),
                "warning",
                &ToldIncursions::default(),
                &["warning".to_owned()],
            )
        };
        assert!(matches!(warn(), UntoldDetail::Untold(_)));
        let mut record = ToldRecordFile::read(&path, main.empty_record());
        let first = SystemTime::now() - Duration::from_hours(1);
        record.stated_at.insert("warning".to_owned(), first);
        publication::publish_record(&path, &record);
        main.forget_for_start(directory.path());
        let mut kept = ToldRecordFile::read(&path, main.empty_record());
        assert_eq!(kept.stated_at.get("warning"), Some(&first));
        kept.stated_at
            .insert("warning".to_owned(), first - TOLD_RECORD_RETENTION);
        publication::publish_record(&path, &kept);
        assert!(
            ToldRecordFile::read_unexpired(&path, main.empty_record(), SystemTime::now())
                .mismatch_warnings
                .is_empty()
        );
        assert!(matches!(warn(), UntoldDetail::Untold(_)));
    }

    #[test]
    fn a_start_keeps_the_warning_and_forgets_the_incursion() {
        let directory = TempDir::new().expect("scratch ledger");
        let main = reader(None);
        let path = main.told_record_path(directory.path());
        let incident_id = IncursionIncidentId::new();
        let mut incursions = ToldIncursions::default();
        incursions.insert(
            "incursion".to_owned(),
            ToldIncursion {
                reservation_id: ReservationId::new(),
                incident_id,
                paths: IncursionPathSet::try_from(vec!["file.rs".parse().expect("valid path")])
                    .expect("one path"),
                holders: ForeignReservationIdSet::try_from(vec![ReservationId::new()])
                    .expect("one holder"),
            },
        );
        let warning = "warning".to_owned();
        assert!(matches!(
            main.tell_once_in(
                directory.path(),
                "warning\nincursion",
                &incursions,
                slice::from_ref(&warning)
            ),
            UntoldDetail::Untold(_)
        ));
        assert!(
            ToldRecordFile::read(&path, main.empty_record())
                .incursions
                .names_incident(incident_id)
        );
        main.forget_for_start(directory.path());
        let kept = ToldRecordFile::read(&path, main.empty_record());
        assert_eq!(kept.lines, [warning].into());
        assert_eq!(kept.stated_at.len(), 1);
        assert!(!kept.incursions.names_incident(incident_id));
    }

    #[derive(Deserialize, Serialize)]
    struct PreviousToldRecordFile {
        harness_session_id: Option<String>,
        agent_id:           Option<String>,
        lines:              BTreeSet<String>,
        #[serde(default)]
        stated_at:          BTreeMap<String, SystemTime>,
        #[serde(default)]
        incursions:         ToldIncursions,
    }

    #[test]
    fn both_versions_read_each_others_records_and_a_start_forgets_old_lines() {
        let directory = TempDir::new().expect("scratch ledger");
        let main = reader(None);
        let path = main.told_record_path(directory.path());
        assert!(matches!(
            main.tell_once_in(
                directory.path(),
                "warning",
                &ToldIncursions::default(),
                &["warning".to_owned()]
            ),
            UntoldDetail::Untold(_)
        ));
        let bytes = fs::read(&path).expect("new record");
        let previous: PreviousToldRecordFile =
            serde_json::from_slice(&bytes).expect("previous reader accepts the new record");
        assert!(previous.lines.contains("warning"));
        publication::publish_record(&path, &previous);
        let record = ToldRecordFile::read(&path, main.empty_record());
        assert_eq!(record.lines, previous.lines);
        assert!(record.mismatch_warnings.is_empty());
        main.forget_for_start(directory.path());
        assert!(!path.exists());
    }

    #[test]
    fn a_repository_is_told_a_line_again_only_after_a_day() {
        let directory = TempDir::new().expect("scratch ledger");
        let is_told = |line| {
            matches!(
                tell_repository_once(directory.path(), line),
                UntoldDetail::Untold(_)
            )
        };
        assert!(is_told("first error"));
        assert!(!is_told("first error"));
        assert!(is_told("second error"));
        assert!(
            untold(&reader(None), &directory, "first error").is_some(),
            "the record of a reader is a different record"
        );

        let path = repository_record_path(directory.path());
        let mut told_record_file = ToldRecordFile::read(&path, ToldRecordFile::empty(None, None));
        told_record_file.stated_at.insert(
            "first error".to_owned(),
            SystemTime::now() - TOLD_RECORD_RETENTION - Duration::from_secs(1),
        );
        publication::publish_record(&path, &told_record_file);
        assert!(is_told("first error"));
        assert!(!is_told("second error"));
    }

    #[test]
    fn only_reader_files_past_the_retention_are_removed() {
        let ledger_directory = TempDir::new().expect("a scratch ledger directory");
        let now = SystemTime::now();
        let expired = now - TOLD_RECORD_RETENTION - Duration::from_secs(60);
        let slow_temporary = format!(
            "{SLOW_CALL_FILE_NAME}.{}{TEMPORARY_FILE_SUFFIX}",
            Uuid::now_v7()
        );
        let old_temporary = format!("{OLD_SAVED_MERGES_FILE}.leftover{TEMPORARY_FILE_SUFFIX}");
        let temporary_saved_merges_file =
            format!("{SAVED_MERGES_FILE}.leftover{TEMPORARY_FILE_SUFFIX}");
        let temporary_reader = format!("hook-told-stale.json.leftover{TEMPORARY_FILE_SUFFIX}");
        let stale_quiet_note = format!("{QUIET_NOTE_FILE_PREFIX}stale{READER_FILE_SUFFIX}");
        let fresh_quiet_note = format!("{QUIET_NOTE_FILE_PREFIX}fresh{READER_FILE_SUFFIX}");
        let paths = [
            ("hook-told-stale.json", expired, false),
            (temporary_reader.as_str(), expired, false),
            ("hook-told-fresh.json", now, true),
            (stale_quiet_note.as_str(), expired, false),
            (fresh_quiet_note.as_str(), now, true),
            (OLD_SAVED_MERGES_FILE, expired, false),
            (old_temporary.as_str(), expired, false),
            (SAVED_MERGES_FILE, now, true),
            (temporary_saved_merges_file.as_str(), expired, false),
            (FAILED_MERGES_FILE, expired, false),
            (slow_temporary.as_str(), expired, false),
            (SLOW_CALL_FILE_NAME, expired, true),
            ("journal.ndjson", expired, true),
        ];
        for (name, modified, _) in paths {
            File::create(ledger_directory.path().join(name))
                .and_then(|file| file.set_modified(modified))
                .expect("the scratch file should take its modification time");
        }

        remove_stale_records(ledger_directory.path(), now);

        for (name, _, kept) in paths {
            assert_eq!(
                ledger_directory.path().join(name).exists(),
                kept,
                "{name} should be kept: {kept}"
            );
        }

        remove_stale_records(
            ledger_directory.path(),
            now + TOLD_RECORD_RETENTION + Duration::from_secs(1),
        );
        assert!(!ledger_directory.path().join(SAVED_MERGES_FILE).exists());
    }
}
