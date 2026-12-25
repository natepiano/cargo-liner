//! Periodic journal compaction and temporary file cleanup.

use std::collections::BTreeSet;
use std::fs;
use std::fs::File;
use std::fs::FileTimes;
use std::fs::Metadata;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use super::journal_compaction::CompactionPreparation;
use super::journal_compaction::CompactionRefusal;
use super::journal_compaction::JournalCompaction;
use super::journal_compaction::JournalCompactionError;
use super::journal_compaction::OriginalJournalLock;
use super::journal_compaction::OriginalJournalLockAttempt;
use super::journal_compaction::replays_agree;
use crate::ids::RecordedAt;
use crate::ids::ReservationId;
use crate::ledger::constants::COMPACTION_PLAN_VERSION;
use crate::ledger::constants::COMPACTION_PUBLICATION_LOCK_WAIT;
use crate::ledger::constants::COMPACTION_PUBLICATION_RETRY_INTERVAL;
use crate::ledger::constants::HISTORY_COMPACTION_CHECK_FILE_NAME;
use crate::ledger::constants::HISTORY_COMPACTION_CHECK_INTERVAL;
use crate::ledger::constants::JOURNAL_COMPACTION_TEMPORARY_FILE_NAME;
use crate::ledger::constants::JOURNAL_COMPACTION_TEMPORARY_GRACE;
use crate::ledger::constants::REPLAY_CHECKPOINT_FILE_NAME;
use crate::ledger::handle::Ledger;
use crate::ledger::identity;
use crate::ledger::journal::JournalReplay;
use crate::ledger::lock::MutationLock;
use crate::ledger::lock::MutationLockError;

/// The journal file an automatic compaction last failed on, which holds automatic compaction back
/// until that file grows past its length then by the compaction threshold, so a defect costs one
/// attempt per threshold of appended bytes instead of one per transaction.
#[derive(Debug, Deserialize, Serialize)]
struct CompactionRefusalMarker {
    /// The device of the journal file.
    device:     u64,
    /// The inode of the journal file.
    inode:      u64,
    /// The journal's length when the compaction failed.
    end_offset: u64,
    /// Why the compaction failed.
    cause:      String,
}

/// The last automatic compaction of a journal file, which the check file stores. A check file with
/// other contents stores no attempt.
#[derive(Debug, Deserialize, Serialize)]
struct LastCompactionAttempt {
    /// The device of the journal file.
    device:       u64,
    /// The inode of the journal file.
    inode:        u64,
    /// The version of the plan. A saved plan of an older version does not hold back a new plan.
    #[serde(default)]
    plan_version: CompactionPlanVersion,
    /// What the attempt did, which sets when the next attempt of this file can start.
    result:       LastCompactionResult,
}

/// The [`COMPACTION_PLAN_VERSION`] of the program that made a plan, the oldest first.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(untagged)]
enum CompactionPlanVersion {
    /// The program stored no version, because it is older than the first version.
    #[default]
    NotStored,
    /// The program stored this version.
    Stored(u32),
}

impl CompactionPlanVersion {
    const CURRENT: Self = Self::Stored(COMPACTION_PLAN_VERSION);
}

/// What the last automatic compaction of a journal file did.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum LastCompactionResult {
    /// The plan left these removable bytes in the file. Evidence or a dependency can keep history
    /// that the replay counts. The next plan waits until the counted bytes grow by the compaction
    /// threshold, also when the kept history becomes removable before that. A plan of an older
    /// [`CompactionPlanVersion`] does not make it wait.
    Planned { removable_bytes: u64 },
    /// The attempt that started at `at` did not end, or it could not publish its rewrite. Each
    /// attempt stores this result before its plan, so a killed command also leaves it. The next
    /// attempt waits for [`COMPACTION_PUBLICATION_RETRY_INTERVAL`].
    NotPublished { at: RecordedAt },
}

/// A temporary file that a compaction or a replay checkpoint write leaves in the ledger directory.
enum TemporaryFile {
    /// A compacted journal, `journal.ndjson.compact.tmp.<uuid>`, which its writer locks.
    CompactedJournal,
    /// The checkpoint or a checkpoint write of a compacted journal. The writer locks the
    /// compacted journal named `owner`, not this file.
    CompactionSidecar { owner: String },
    /// A replay checkpoint write, `replay-checkpoint.json.<uuid>.tmp`, which its writer locks.
    CheckpointWrite,
}

/// A ledger directory entry that is not a [`TemporaryFile`].
struct OtherFile;

impl TemporaryFile {
    /// The file whose lock shows that a writer still uses the temporary file at `path` in
    /// `directory`.
    fn owner(&self, path: &Path, directory: &Path) -> PathBuf {
        match self {
            Self::CompactedJournal | Self::CheckpointWrite => path.to_path_buf(),
            Self::CompactionSidecar { owner } => directory.join(owner),
        }
    }
}

impl TryFrom<&str> for TemporaryFile {
    type Error = OtherFile;

    /// The kind of the temporary file named `name`.
    fn try_from(name: &str) -> Result<Self, OtherFile> {
        let is_uuid = |id: &str| Uuid::parse_str(id).is_ok();
        if let Some(suffix) = name
            .strip_prefix(JOURNAL_COMPACTION_TEMPORARY_FILE_NAME)
            .and_then(|rest| rest.strip_prefix('.'))
        {
            let (journal_id, sidecar) = suffix.split_once('.').unwrap_or((suffix, ""));
            if !is_uuid(journal_id) {
                return Err(OtherFile);
            }
            let owner = format!("{JOURNAL_COMPACTION_TEMPORARY_FILE_NAME}.{journal_id}");
            return match sidecar {
                "" => Ok(Self::CompactedJournal),
                "checkpoint" => Ok(Self::CompactionSidecar { owner }),
                write => write
                    .strip_prefix("checkpoint.")
                    .and_then(|write| write.strip_suffix(".tmp"))
                    .filter(|write_id| is_uuid(write_id))
                    .map(|_| Self::CompactionSidecar { owner })
                    .ok_or(OtherFile),
            };
        }
        name.strip_prefix(REPLAY_CHECKPOINT_FILE_NAME)
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|rest| rest.strip_suffix(".tmp"))
            .filter(|write_id| is_uuid(write_id))
            .map(|_| Self::CheckpointWrite)
            .ok_or(OtherFile)
    }
}

/// A compaction that the counts of one replay make due. It does not keep that replay, so the caller
/// can free it before [`Ledger::compact_due`] replays the journal.
pub(in crate::ledger) struct DueCompaction {
    /// The removable bytes that the replay counts.
    counted_bytes: u64,
    /// The locked check file of a maintenance check. A compaction outside that check has none.
    marker:        Option<File>,
    now:           RecordedAt,
}

impl Ledger {
    /// Check for abandoned files, and return the compaction that the transaction made due.
    pub(in crate::ledger) fn due_compaction(
        &self,
        replay: &JournalReplay,
    ) -> Option<DueCompaction> {
        self.due_compaction_with_clock(replay, RecordedAt::now)
    }

    fn due_compaction_with_clock(
        &self,
        replay: &JournalReplay,
        now: impl FnOnce() -> RecordedAt,
    ) -> Option<DueCompaction> {
        let check = self.begin_compaction_check();
        if check.is_some() {
            std::mem::drop(self.remove_abandoned_compaction_files());
        }

        if check.is_none() && replay.superseded.droppable_bytes < self.compaction_threshold_bytes {
            return None;
        }
        let now = now();
        let expired = replay.finished_history.expired(&now);
        // Only a maintenance check compacts expired history.
        if check.is_none() && !expired.is_empty() {
            return None;
        }
        let counted_bytes = removable_bytes(replay, &expired);
        self.compaction_is_due(counted_bytes, &now)
            .then_some(DueCompaction {
                counted_bytes,
                marker: check,
                now,
            })
    }

    /// Do a due compaction. A failure leaves the journal whole, so it never fails the command.
    pub(in crate::ledger) fn compact_due(&self, due_compaction: DueCompaction) {
        std::mem::drop(self.attempt_compaction(due_compaction, replays_agree));
    }

    /// Whether the `counted_bytes` of a replay permit a compaction at `now`.
    fn compaction_is_due(&self, counted_bytes: u64, now: &RecordedAt) -> bool {
        counted_bytes >= self.compaction_threshold_bytes
            && !self.compaction_held_back()
            && !self.last_attempt_holds_back(counted_bytes, now)
    }

    /// The path of the check file, which stores the [`LastCompactionAttempt`].
    fn compaction_check_path(&self) -> PathBuf {
        self.paths
            .directory
            .join(HISTORY_COMPACTION_CHECK_FILE_NAME)
    }

    /// Lock the periodic maintenance marker without waiting. Stamp it before expensive work.
    fn begin_compaction_check(&self) -> Option<File> {
        let checked = self.compaction_check_path();
        if fs::metadata(&checked).is_ok_and(|metadata| recently_checked(&metadata)) {
            return None;
        }
        let mut marker = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(checked)
            .ok()?;
        marker.try_lock().ok()?;
        let metadata = marker.metadata().ok()?;
        if recently_checked(&metadata) {
            return None;
        }

        if metadata.len() == 0 {
            marker.write_all(b"null").ok()?;
            marker.seek(SeekFrom::Start(0)).ok()?;
        } else {
            marker
                .set_times(FileTimes::new().set_modified(SystemTime::now()))
                .ok()?;
        }
        Some(marker)
    }

    /// Try a due compaction. Store [`LastCompactionResult::NotPublished`] before
    /// [`Self::prepare_due_compaction`], so that the next commands do not repeat a plan that was
    /// killed or a rewrite that was not published. A complete plan replaces that result. A failure
    /// also stores a [`CompactionRefusalMarker`], but not for
    /// [`CompactionRefusal::IncompleteFinalRecord`]. Another command can be writing that record, so
    /// it is no defect of the journal.
    fn attempt_compaction(
        &self,
        due_compaction: DueCompaction,
        agree: fn(&JournalReplay, &JournalReplay) -> bool,
    ) -> Result<Option<JournalCompaction>, JournalCompactionError> {
        let DueCompaction {
            counted_bytes,
            mut marker,
            now,
        } = due_compaction;
        if let Ok(journal) = fs::metadata(&self.paths.journal) {
            std::mem::drop(self.record_last_attempt(
                marker.as_mut(),
                &journal,
                LastCompactionResult::NotPublished { at: now.clone() },
            ));
        }
        let compaction = self.prepare_due_compaction(counted_bytes, agree, marker.as_mut(), &now);
        if let Err(error) = &compaction
            && !matches!(
                error,
                JournalCompactionError::Refused(_, CompactionRefusal::IncompleteFinalRecord)
            )
        {
            std::mem::drop(self.record_refusal(error));
        }
        compaction
    }

    /// Build and verify the rewrite, then publish it.
    ///
    /// The caller must not hold the mutation lock. The wait for that lock ends after
    /// [`COMPACTION_PUBLICATION_LOCK_WAIT`], and the original journal lock must be free at once. A
    /// held lock, or a new record that names a removed reservation, gives up this attempt with
    /// `None`. A plan that frees too few bytes writes no journal. That plan and a published rewrite
    /// store [`LastCompactionResult::Planned`].
    pub(super) fn prepare_due_compaction(
        &self,
        counted_bytes: u64,
        agree: fn(&JournalReplay, &JournalReplay) -> bool,
        marker: Option<&mut File>,
        now: &RecordedAt,
    ) -> Result<Option<JournalCompaction>, JournalCompactionError> {
        let repo_instance_id = identity::read_repo_instance_id(&self.paths.repo_instance_id)?;
        let mut prepared = match self.prepare_compaction(
            repo_instance_id,
            agree,
            now,
            self.compaction_threshold_bytes,
        )? {
            CompactionPreparation::Ready(prepared) => prepared,
            CompactionPreparation::Unchanged(journal) => {
                std::mem::drop(self.record_last_attempt(
                    marker,
                    &journal,
                    LastCompactionResult::Planned {
                        removable_bytes: counted_bytes,
                    },
                ));
                return Ok(Some(JournalCompaction::NothingToCompact));
            },
        };
        let lock = match MutationLock::acquire(&self.paths.lock, COMPACTION_PUBLICATION_LOCK_WAIT) {
            Ok(lock) => lock,
            Err(MutationLockError::AcquisitionTimedOut(_)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !prepared.include_committed_tail(&self.paths.journal)? {
            return Ok(None);
        }
        let OriginalJournalLockAttempt::Acquired(original_journal) =
            OriginalJournalLock::try_acquire(&self.paths.journal)?
        else {
            return Ok(None);
        };
        self.publish_compacted(&prepared, original_journal, repo_instance_id, &mut |_| {})?;
        let journal = fs::metadata(&self.paths.journal);
        std::mem::drop(lock);
        if let Ok(journal) = journal {
            let expired = prepared.replay.finished_history.expired(now);
            std::mem::drop(self.record_last_attempt(
                marker,
                &journal,
                LastCompactionResult::Planned {
                    removable_bytes: removable_bytes(&prepared.replay, &expired),
                },
            ));
        }
        Ok(Some(prepared.result.clone()))
    }

    /// Store the `result` of the last attempt for `journal` in the check file. Without the
    /// `marker` of a maintenance check, lock the check file here. If another check holds it, store
    /// nothing.
    fn record_last_attempt(
        &self,
        marker: Option<&mut File>,
        journal: &Metadata,
        result: LastCompactionResult,
    ) -> std::io::Result<()> {
        let attempt = LastCompactionAttempt {
            device: journal.dev(),
            inode: journal.ino(),
            plan_version: CompactionPlanVersion::CURRENT,
            result,
        };
        if let Some(marker) = marker {
            return write_last_attempt(marker, &attempt);
        }
        let mut marker = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.compaction_check_path())?;
        marker.try_lock().map_err(std::io::Error::other)?;
        write_last_attempt(&mut marker, &attempt)
    }

    /// Whether a failed automatic compaction of the current journal file holds the next one back:
    /// the journal has not grown past its length at that failure by the compaction threshold.
    fn compaction_held_back(&self) -> bool {
        let (Ok(marker), Ok(journal)) = (
            fs::read(&self.paths.compaction_refusal),
            fs::metadata(&self.paths.journal),
        ) else {
            return false;
        };
        serde_json::from_slice::<CompactionRefusalMarker>(&marker).is_ok_and(|marker| {
            marker.device == journal.dev()
                && marker.inode == journal.ino()
                && journal.len()
                    <= marker
                        .end_offset
                        .saturating_add(self.compaction_threshold_bytes)
        })
    }

    /// Whether the last attempt for the current journal file holds the next one back at `now`, when
    /// the replay counts `counted_bytes` as removable.
    fn last_attempt_holds_back(&self, counted_bytes: u64, now: &RecordedAt) -> bool {
        let (Ok(marker), Ok(journal)) = (
            fs::read(self.compaction_check_path()),
            fs::metadata(&self.paths.journal),
        ) else {
            return false;
        };
        serde_json::from_slice::<LastCompactionAttempt>(&marker).is_ok_and(|attempt| {
            attempt.device == journal.dev()
                && attempt.inode == journal.ino()
                && match attempt.result {
                    LastCompactionResult::Planned { removable_bytes } => {
                        attempt.plan_version >= CompactionPlanVersion::CURRENT
                            && counted_bytes
                                < removable_bytes.saturating_add(self.compaction_threshold_bytes)
                    },
                    LastCompactionResult::NotPublished { at } => {
                        at.elapsed_until(now) < COMPACTION_PUBLICATION_RETRY_INTERVAL
                    },
                }
        })
    }

    /// Store the [`CompactionRefusalMarker`] of an automatic compaction that failed with `error`,
    /// naming the journal file and its length now.
    fn record_refusal(&self, error: &JournalCompactionError) -> std::io::Result<()> {
        let journal = fs::metadata(&self.paths.journal)?;
        let marker = CompactionRefusalMarker {
            device:     journal.dev(),
            inode:      journal.ino(),
            end_offset: journal.len(),
            cause:      error.to_string(),
        };
        fs::write(&self.paths.compaction_refusal, serde_json::to_vec(&marker)?)
    }

    /// Reclaim old temporary files whose writers released their locks.
    pub(super) fn remove_abandoned_compaction_files(&self) -> std::io::Result<()> {
        for entry in fs::read_dir(&self.paths.directory)?.flatten() {
            let Some(Ok(temporary_file)) = entry.file_name().to_str().map(TemporaryFile::try_from)
            else {
                continue;
            };
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file()
                || !metadata
                    .modified()
                    .and_then(|time| time.elapsed().map_err(std::io::Error::other))
                    .is_ok_and(|age| age >= JOURNAL_COMPACTION_TEMPORARY_GRACE)
            {
                continue;
            }
            let path = entry.path();
            let _lock =
                match open_temporary_owner(&temporary_file.owner(&path, &self.paths.directory)) {
                    Ok(file) if file.try_lock().is_ok() => Some(file),
                    Err(error) if error.kind() == ErrorKind::NotFound => None,
                    _ => continue,
                };
            std::mem::drop(remove_if_exists(&path));
            if matches!(temporary_file, TemporaryFile::CompactedJournal) {
                std::mem::drop(remove_if_exists(&path.with_added_extension("checkpoint")));
            }
        }
        Ok(())
    }
}

/// An estimate of the journal bytes that a compaction frees. No record counts two times. The count
/// reads only the replay, so that a check below the threshold starts no Git process.
///
/// A compaction can free fewer bytes, because evidence or a dependency keeps some of the `expired`
/// reservations. It can also free more bytes, because the count leaves out each record with no
/// single owner, for example an overlap refusal or an answer without a reservation.
pub(super) fn removable_bytes(replay: &JournalReplay, expired: &BTreeSet<ReservationId>) -> u64 {
    replay.superseded.droppable_bytes
        + replay.superseded.bytes_named_only_by(expired)
        + replay.finished_history.record_bytes_of(expired)
}

/// Whether the last maintenance check still prevents a new check.
fn recently_checked(metadata: &Metadata) -> bool {
    metadata.len() != 0
        && metadata
            .modified()
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|elapsed| elapsed < HISTORY_COMPACTION_CHECK_INTERVAL)
}

fn write_last_attempt(marker: &mut File, attempt: &LastCompactionAttempt) -> std::io::Result<()> {
    let contents = serde_json::to_vec(attempt)?;
    marker.seek(SeekFrom::Start(0))?;
    marker.write_all(&contents)?;
    marker.set_len(u64::try_from(contents.len()).map_err(std::io::Error::other)?)
}

fn open_temporary_owner(path: &Path) -> std::io::Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "temporary owner is not a file",
        ));
    }
    File::open(path)
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Delete the refusal marker so the next due transaction retries compaction.
pub(in crate::ledger) fn remove_refusal(path: &Path) -> std::io::Result<()> {
    remove_if_exists(path)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::error::Error;
    use std::fs;
    use std::fs::File;
    use std::fs::FileTimes;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::panic;
    use std::panic::AssertUnwindSafe;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;
    use std::time::SystemTime;

    use serde::Deserialize;
    use serde_json::Value;
    use uuid::Uuid;

    use super::CompactionRefusalMarker;
    use super::DueCompaction;
    use super::LastCompactionAttempt;
    use super::LastCompactionResult;
    use super::removable_bytes;
    use super::remove_refusal;
    use super::replays_agree;
    use crate::ids::EventId;
    use crate::ids::RecordedAt;
    use crate::ids::ReservationId;
    use crate::ledger::ClaimHeadSnapshot;
    use crate::ledger::compaction::fixtures;
    use crate::ledger::compaction::fixtures::CompactionFixture;
    use crate::ledger::compaction::journal_compaction::CompactionRefusal;
    use crate::ledger::compaction::journal_compaction::JournalCompaction;
    use crate::ledger::compaction::journal_compaction::JournalCompactionError;
    use crate::ledger::constants::COMPACTION_PLAN_VERSION;
    use crate::ledger::constants::COMPACTION_PUBLICATION_RETRY_INTERVAL;
    use crate::ledger::constants::HISTORY_COMPACTION_CHECK_INTERVAL;
    use crate::ledger::constants::JOURNAL_COMPACTION_TEMPORARY_FILE_NAME;
    use crate::ledger::constants::JOURNAL_COMPACTION_TEMPORARY_GRACE;
    use crate::ledger::constants::MUTATING_VERB_CONTENTION_TOLERANCE;
    use crate::ledger::constants::REPLAY_CHECKPOINT_FILE_NAME;
    use crate::ledger::handle::Ledger;
    use crate::ledger::journal::Journal;
    use crate::ledger::journal::JournalEvent;
    use crate::ledger::journal::JournalOperation;
    use crate::ledger::journal::JournalReplay;
    use crate::ledger::lock::MutationLock;
    use crate::test_work::WorkCounter;

    /// How long the test's original journal lock holder waits for its release. A compaction that
    /// waited for that lock would take this long.
    const JOURNAL_LOCK_HOLD_LIMIT: Duration = Duration::from_secs(5);

    impl Ledger {
        /// Compact the journal when `replay` makes it due, as a transaction does at its end.
        fn maintain_compaction(&self, replay: &JournalReplay) {
            self.maintain_compaction_with_clock(replay, RecordedAt::now);
        }

        fn maintain_compaction_with_clock(
            &self,
            replay: &JournalReplay,
            now: impl FnOnce() -> RecordedAt,
        ) {
            if let Some(due_compaction) = self.due_compaction_with_clock(replay, now) {
                self.compact_due(due_compaction);
            }
        }

        /// Try a compaction outside a maintenance check when `counted_bytes` make it due.
        fn attempt_due_compaction(
            &self,
            counted_bytes: u64,
            agree: fn(&JournalReplay, &JournalReplay) -> bool,
            marker: Option<File>,
            now: &RecordedAt,
        ) -> Result<Option<JournalCompaction>, JournalCompactionError> {
            if !self.compaction_is_due(counted_bytes, now) {
                return Ok(None);
            }
            self.attempt_compaction(
                DueCompaction {
                    counted_bytes,
                    marker,
                    now: now.clone(),
                },
                agree,
            )
        }
    }

    /// Another command can write a record while an automatic compaction reads the journal without a
    /// lock. That is no defect, so the next try waits 10 minutes and not for 16 MiB of new records.
    #[test]
    fn a_record_in_progress_does_not_hold_compaction_back_like_a_defect()
    -> Result<(), Box<dyn Error>> {
        let mut fixture = CompactionFixture::round_trip()?;
        let droppable = fixtures::superseded_bytes(&fixture.ledger)?;
        fixture.ledger.compaction_threshold_bytes = droppable;
        let complete = fixture.journal()?;
        let journal = &fixture.ledger.paths.journal;
        File::options()
            .append(true)
            .open(journal)?
            .write_all(b"{\"schema_version\"")?;

        let failed_at = "2020-01-01T00:00:00.000Z".parse::<RecordedAt>()?;
        let compaction =
            fixture
                .ledger
                .attempt_due_compaction(droppable, replays_agree, None, &failed_at);
        assert!(matches!(
            compaction,
            Err(JournalCompactionError::Refused(
                _,
                CompactionRefusal::IncompleteFinalRecord
            ))
        ));
        assert!(!fixture.ledger.paths.compaction_refusal.exists());

        File::options()
            .write(true)
            .open(journal)?
            .set_len(u64::try_from(complete.len())?)?;
        let retry_at = failed_at.later_by(COMPACTION_PUBLICATION_RETRY_INTERVAL);
        let compaction =
            fixture
                .ledger
                .attempt_due_compaction(droppable, replays_agree, None, &retry_at)?;
        assert!(matches!(
            compaction,
            Some(JournalCompaction::Compacted { .. })
        ));
        Ok(())
    }

    #[test]
    fn history_compaction_throttles_an_unpublished_attempt() -> Result<(), Box<dyn Error>> {
        let (events, _, _) = fixtures::finished_history_events()?;
        let mut fixture = CompactionFixture::holding(events)?;
        fixture.ledger.compaction_threshold_bytes = 1;
        let ledger = &fixture.ledger;
        let original = fixture.journal()?;
        let replay = Journal::replay_read_only(&ledger.paths.journal)?;
        assert!(
            !replay
                .finished_history
                .expired(&RecordedAt::now())
                .is_empty()
        );
        assert_eq!(replay.superseded.droppable_bytes, 0);

        let failed_at = "2020-01-03T00:00:00.000Z".parse::<RecordedAt>()?;
        let retry_at = failed_at.later_by(COMPACTION_PUBLICATION_RETRY_INTERVAL);
        let holder = MutationLock::acquire(&ledger.paths.lock, Duration::ZERO)?;
        ledger.maintain_compaction_with_clock(&replay, || failed_at);
        drop(holder);

        let marker = ledger.compaction_check_path();
        assert!(
            marker.is_file(),
            "a failed publication must start the cooldown"
        );
        ledger.maintain_compaction_with_clock(&replay, || retry_at.clone());
        assert_eq!(
            fixture.journal()?,
            original,
            "a recent check must prevent a retry"
        );

        age_file(&marker, HISTORY_COMPACTION_CHECK_INTERVAL)?;
        ledger.maintain_compaction_with_clock(&replay, || retry_at);
        assert!(
            fixture.journal()?.len() < original.len(),
            "history must compact after the cooldown"
        );
        Ok(())
    }

    #[test]
    fn combined_compaction_obeys_the_marker_lock_and_cooldown() -> Result<(), Box<dyn Error>> {
        let (mut history, _, _) = fixtures::finished_history_events()?;
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        history.truncate(2);
        history.extend_from_slice(&events[..rejected]);
        fixtures::number_generations(&mut history);
        let mut fixture = CompactionFixture::holding(history)?;
        fixture.ledger.compaction_threshold_bytes = 1;
        let ledger = &fixture.ledger;
        let original = fixture.journal()?;
        let replay = Journal::replay_read_only(&ledger.paths.journal)?;
        assert!(
            !replay
                .finished_history
                .expired(&RecordedAt::now())
                .is_empty()
        );
        assert!(replay.superseded.droppable_bytes >= ledger.compaction_threshold_bytes);

        let holder = ledger
            .begin_compaction_check()
            .ok_or("the marker should be available")?;
        let marker = ledger.compaction_check_path();
        age_file(&marker, HISTORY_COMPACTION_CHECK_INTERVAL)?;
        ledger.maintain_compaction(&replay);
        assert_eq!(
            fixture.journal()?,
            original,
            "the held marker must prevent compaction"
        );
        drop(holder);

        File::options()
            .write(true)
            .open(&marker)?
            .set_times(FileTimes::new().set_modified(SystemTime::now()))?;
        ledger.maintain_compaction(&replay);
        assert_eq!(
            fixture.journal()?,
            original,
            "the cooldown must prevent compaction"
        );

        age_file(&marker, HISTORY_COMPACTION_CHECK_INTERVAL)?;
        ledger.maintain_compaction(&replay);
        assert!(
            fixture.journal()?.len() < original.len(),
            "both triggers must compact after the cooldown"
        );
        Ok(())
    }

    #[test]
    fn history_below_the_threshold_leaves_the_journal_unread() -> Result<(), Box<dyn Error>> {
        let (events, expired, live) = fixtures::finished_history_events()?;
        let mut fixture = CompactionFixture::holding(events)?;
        let original = fixture.journal()?;
        let inode = fs::metadata(&fixture.ledger.paths.journal)?.ino();
        let marker = fixture.ledger.compaction_check_path();
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        let removable = removable_bytes(&replay, &BTreeSet::from([expired]));

        fixture.ledger.compaction_threshold_bytes = removable + 1;
        fixture.ledger.maintain_compaction(&replay);
        assert_eq!(fixture.journal()?, original);
        assert_eq!(fs::metadata(&fixture.ledger.paths.journal)?.ino(), inode);
        assert_eq!(fs::read(&marker)?, b"null", "make no plan");

        age_file(&marker, HISTORY_COMPACTION_CHECK_INTERVAL)?;
        fixture.ledger.compaction_threshold_bytes = removable;
        fixture.ledger.maintain_compaction(&replay);
        assert_eq!(freed_bytes(&fixture, &original)?, removable);
        let retained = Journal::replay_read_only(&fixture.ledger.paths.journal)?
            .reservations
            .map_err(|error| error.to_string())?;
        assert!(retained.reservation(expired).is_err());
        assert!(retained.reservation(live).is_ok());
        Ok(())
    }

    #[test]
    fn superseded_records_and_expired_history_share_one_threshold() -> Result<(), Box<dyn Error>> {
        let (mut history, expired, _) = fixtures::finished_history_events()?;
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        history.truncate(2);
        let mut extent = history[0].clone();
        extent.event_id = EventId::new();
        extent.operation = fixtures::legacy_extent(expired)?;
        history.insert(1, extent);
        history.extend_from_slice(&events[..rejected]);
        fixtures::number_generations(&mut history);
        let mut fixture = CompactionFixture::holding(history)?;
        let original = fixture.journal()?;
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        let removable = removable_bytes(&replay, &BTreeSet::from([expired]));
        let superseded = replay.superseded.droppable_bytes;
        assert!(superseded > 0 && superseded < removable);

        fixture.ledger.compaction_threshold_bytes = removable;
        fixture.ledger.maintain_compaction(&replay);
        assert_eq!(freed_bytes(&fixture, &original)?, removable);
        Ok(())
    }

    #[test]
    fn kept_history_waits_for_a_threshold_of_new_removable_bytes() -> Result<(), Box<dyn Error>> {
        let (mut events, expired, _) = fixtures::finished_history_events()?;
        let mut live_claim = events.pop().ok_or("the fixture has a live claim")?;
        let mut fixture = CompactionFixture::holding(events)?;
        let JournalOperation::Claim { head_snapshot, .. } = &mut live_claim.operation else {
            return Err("expected a live claim".into());
        };
        let (ClaimHeadSnapshot::Branch { head, .. } | ClaimHeadSnapshot::Detached { head }) =
            head_snapshot;
        *head = crate::ledger::test_support::claim_base(fixture.repository.path()).into();
        let candidates = BTreeSet::from([expired]);
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        let threshold = removable_bytes(&replay, &candidates);
        fixture.ledger.compaction_threshold_bytes = threshold;
        let ledger = &fixture.ledger;
        let inode = fs::metadata(&ledger.paths.journal)?.ino();
        let marker = ledger.compaction_check_path();

        // The final record keeps the only candidate.
        ledger.maintain_compaction(&replay);
        let saved = fs::read(&marker)?;
        assert_eq!(
            saved_result(ledger)?,
            LastCompactionResult::Planned {
                removable_bytes: threshold,
            }
        );

        let renewal = JournalOperation::Renew {
            reservation_id: expired,
        };
        age_file(&marker, HISTORY_COMPACTION_CHECK_INTERVAL)?;
        fixtures::append(ledger, &renewal)?;
        assert_eq!(fs::read(&marker)?, saved, "keep the saved plan");
        fixtures::append(ledger, &live_claim.operation)?;
        age_file(&marker, HISTORY_COMPACTION_CHECK_INTERVAL)?;
        ledger.maintain_compaction(&Journal::replay_read_only(&ledger.paths.journal)?);
        assert_eq!(fs::metadata(&ledger.paths.journal)?.ino(), inode);

        let grown = loop {
            fixtures::append(ledger, &renewal)?;
            let replay = Journal::replay_read_only(&ledger.paths.journal)?;
            if removable_bytes(&replay, &candidates) >= 2 * threshold {
                break replay;
            }
        };
        age_file(&marker, HISTORY_COMPACTION_CHECK_INTERVAL)?;
        ledger.maintain_compaction(&grown);
        assert_ne!(fs::read(&marker)?, saved, "make a new plan");
        Ok(())
    }

    #[test]
    fn kept_history_that_becomes_removable_waits_for_a_threshold_of_new_removable_bytes()
    -> Result<(), Box<dyn Error>> {
        let (mut events, expired, _) = fixtures::finished_history_events()?;
        let live_claim = events.pop().ok_or("the fixture has a live claim")?;
        let mut fixture = CompactionFixture::holding(events.clone())?;
        let candidates = BTreeSet::from([expired]);
        let kept = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        let threshold = removable_bytes(&kept, &candidates);
        fixture.ledger.compaction_threshold_bytes = threshold;
        let ledger = &fixture.ledger;
        let inode = fs::metadata(&ledger.paths.journal)?.ino();
        let now = RecordedAt::now();
        let attempt = |counted| ledger.attempt_due_compaction(counted, replays_agree, None, &now);
        // Write the same journal file again, with the live claim as its final record.
        let write_with_live_claim =
            |history: &[JournalEvent]| -> Result<JournalReplay, Box<dyn Error>> {
                let mut events = history.to_vec();
                events.push(live_claim.clone());
                fixtures::number_generations(&mut events);
                fixtures::name_repository(&mut events, fixture.repo_instance_id);
                fs::write(&ledger.paths.journal, fixtures::journal_bytes(&events)?.0)?;
                Ok(Journal::replay_read_only(&ledger.paths.journal)?)
            };

        // The final record keeps the only candidate.
        assert_eq!(
            attempt(threshold)?,
            Some(JournalCompaction::NothingToCompact)
        );
        assert_eq!(attempt(threshold)?, None, "a plan without a check is saved");

        let removable = write_with_live_claim(&events)?;
        assert_eq!(removable_bytes(&removable, &candidates), threshold);
        assert_eq!(attempt(threshold)?, None);
        assert_eq!(fs::metadata(&ledger.paths.journal)?.ino(), inode);

        let (grown, counted) = loop {
            let mut renewal = events[0].clone();
            renewal.event_id = EventId::new();
            renewal.operation = JournalOperation::Renew {
                reservation_id: expired,
            };
            events.push(renewal);
            let replay = write_with_live_claim(&events)?;
            let counted = removable_bytes(&replay, &candidates);
            if counted >= 2 * threshold {
                break (fixture.journal()?, counted);
            }
        };
        assert!(matches!(
            attempt(counted)?,
            Some(JournalCompaction::Compacted { .. })
        ));
        assert_eq!(freed_bytes(&fixture, &grown)?, counted);
        Ok(())
    }

    /// A journal whose only expired reservation stays, and its counted bytes. These bytes are also
    /// the compaction threshold.
    fn kept_candidate() -> Result<(CompactionFixture, u64), Box<dyn Error>> {
        let (mut events, expired, _) = fixtures::finished_history_events()?;
        // Without the live claim, the final record keeps the only candidate.
        events.pop().ok_or("the fixture has a live claim")?;
        let mut fixture = CompactionFixture::holding(events)?;
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        let counted = removable_bytes(&replay, &BTreeSet::from([expired]));
        fixture.ledger.compaction_threshold_bytes = counted;
        Ok((fixture, counted))
    }

    /// Write `attempt` to the check file for the current journal file, as another program stores
    /// it. Returns the path of the check file.
    fn save_attempt(ledger: &Ledger, mut attempt: Value) -> Result<PathBuf, Box<dyn Error>> {
        let journal = fs::metadata(&ledger.paths.journal)?;
        attempt["device"] = journal.dev().into();
        attempt["inode"] = journal.ino().into();
        let marker = ledger.compaction_check_path();
        fs::write(&marker, serde_json::to_vec(&attempt)?)?;
        Ok(marker)
    }

    /// The result that the check file stores.
    fn saved_result(ledger: &Ledger) -> Result<LastCompactionResult, Box<dyn Error>> {
        let saved = fs::read(ledger.compaction_check_path())?;
        Ok(serde_json::from_slice::<LastCompactionAttempt>(&saved)?.result)
    }

    /// The last time at which an attempt at `at` that published nothing holds back the next one.
    fn before_retry(at: &RecordedAt) -> RecordedAt {
        at.later_by(COMPACTION_PUBLICATION_RETRY_INTERVAL.saturating_sub(Duration::from_millis(1)))
    }

    #[test]
    fn a_saved_plan_of_a_newer_program_holds_back_the_next_plan() -> Result<(), Box<dyn Error>> {
        let (fixture, counted) = kept_candidate()?;
        let ledger = &fixture.ledger;
        let marker = save_attempt(
            ledger,
            serde_json::json!({
                "plan_version": COMPACTION_PLAN_VERSION + 1,
                "result": {"planned": {"removable_bytes": counted}},
            }),
        )?;
        let saved = fs::read(&marker)?;
        let now = RecordedAt::now();

        assert_eq!(
            ledger.attempt_due_compaction(counted, replays_agree, None, &now)?,
            None
        );
        assert_eq!(fs::read(&marker)?, saved, "the newer result stays");
        Ok(())
    }

    #[test]
    fn a_saved_plan_of_an_older_program_does_not_hold_back_one_new_plan()
    -> Result<(), Box<dyn Error>> {
        /// The attempt that an older program reads.
        #[derive(Deserialize)]
        struct OlderAttempt {
            inode:  u64,
            result: LastCompactionResult,
        }

        let (fixture, counted) = kept_candidate()?;
        let ledger = &fixture.ledger;
        let journal = fs::metadata(&ledger.paths.journal)?;
        let marker = save_attempt(
            ledger,
            serde_json::json!({"result": {"planned": {"removable_bytes": counted}}}),
        )?;
        let now = RecordedAt::now();
        let attempt = || ledger.attempt_due_compaction(counted, replays_agree, None, &now);

        assert_eq!(attempt()?, Some(JournalCompaction::NothingToCompact));
        assert_eq!(attempt()?, None, "the new result holds back the next plan");
        let older = serde_json::from_slice::<OlderAttempt>(&fs::read(&marker)?)?;
        assert_eq!(older.inode, journal.ino());
        assert_eq!(
            older.result,
            LastCompactionResult::Planned {
                removable_bytes: counted,
            }
        );
        Ok(())
    }

    #[test]
    fn an_unpublished_attempt_of_an_older_program_delays_the_plan_only_for_the_interval()
    -> Result<(), Box<dyn Error>> {
        let (fixture, counted) = kept_candidate()?;
        let ledger = &fixture.ledger;
        let failed_at = RecordedAt::now();
        save_attempt(
            ledger,
            serde_json::json!({"result": {"not_published": {"at": failed_at}}}),
        )?;
        let attempt =
            |now: RecordedAt| ledger.attempt_due_compaction(counted, replays_agree, None, &now);

        assert_eq!(attempt(before_retry(&failed_at))?, None);
        assert_eq!(
            attempt(failed_at.later_by(COMPACTION_PUBLICATION_RETRY_INTERVAL))?,
            Some(JournalCompaction::NothingToCompact)
        );
        Ok(())
    }

    #[test]
    fn a_refusal_marker_prevents_the_new_plan_after_a_plan_of_an_older_program()
    -> Result<(), Box<dyn Error>> {
        let (fixture, counted) = kept_candidate()?;
        let ledger = &fixture.ledger;
        let marker = save_attempt(
            ledger,
            serde_json::json!({"result": {"planned": {"removable_bytes": counted}}}),
        )?;
        let saved = fs::read(&marker)?;
        ledger.record_refusal(&JournalCompactionError::Refused(
            ledger.paths.journal.clone(),
            CompactionRefusal::ReplayMismatch,
        ))?;
        let now = RecordedAt::now();
        let attempt = || ledger.attempt_due_compaction(counted, replays_agree, None, &now);

        assert_eq!(attempt()?, None);
        assert_eq!(fs::read(&marker)?, saved, "make no plan");
        remove_refusal(&ledger.paths.compaction_refusal)?;
        assert_eq!(attempt()?, Some(JournalCompaction::NothingToCompact));
        Ok(())
    }

    #[test]
    fn a_check_after_a_rewrite_makes_no_plan_for_the_history_that_the_rewrite_kept()
    -> Result<(), Box<dyn Error>> {
        let (events, expires, _) = two_finished_histories()?;
        let mut fixture = CompactionFixture::holding(events)?;
        let original = fixture.journal()?;
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        let threshold = removable_bytes(&replay, &BTreeSet::from([expires]));
        fixture.ledger.compaction_threshold_bytes = threshold;
        let ledger = &fixture.ledger;
        ledger.maintain_compaction(&replay);
        assert_eq!(freed_bytes(&fixture, &original)?, threshold);

        let compacted = Journal::replay_read_only(&ledger.paths.journal)?;
        let now = RecordedAt::now();
        let counted = removable_bytes(&compacted, &compacted.finished_history.expired(&now));
        assert!(counted >= threshold, "the final record keeps counted bytes");
        assert_eq!(
            ledger.attempt_due_compaction(counted, replays_agree, None, &now)?,
            None
        );
        Ok(())
    }

    /// Two finished histories of the same size. The final record keeps the second one. Returns the
    /// first and the second reservation after the events.
    fn two_finished_histories()
    -> Result<(Vec<JournalEvent>, ReservationId, ReservationId), Box<dyn Error>> {
        let (mut older, anchored, _) = fixtures::finished_history_events()?;
        older.pop().ok_or("expected a live claim")?;
        let (mut events, expires, _) = fixtures::finished_history_events()?;
        events.pop().ok_or("expected a live claim")?;
        for event in &mut events {
            event.at = "2020-01-02T00:00:00.000Z".parse()?;
        }
        events.extend(older);
        fixtures::number_generations(&mut events);
        Ok((events, expires, anchored))
    }

    /// The bytes that the compaction of a journal with the `original` bytes removed.
    fn freed_bytes(fixture: &CompactionFixture, original: &[u8]) -> Result<u64, Box<dyn Error>> {
        let freed = original
            .len()
            .checked_sub(fixture.journal()?.len())
            .ok_or("the journal grew")?;
        Ok(u64::try_from(freed)?)
    }

    #[test]
    fn a_history_plan_needs_a_new_scan_when_another_reservation_expires()
    -> Result<(), Box<dyn Error>> {
        let (events, expires, anchored) = two_finished_histories()?;
        let mut fixture = CompactionFixture::holding(events)?;
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        fixture.ledger.compaction_threshold_bytes =
            removable_bytes(&replay, &BTreeSet::from([expires]));
        let ledger = &fixture.ledger;
        let marker = ledger.compaction_check_path();
        let original = fixture.journal()?;
        let before_expiry = "2020-01-03T00:00:00.000Z".parse()?;
        ledger.maintain_compaction_with_clock(&replay, || before_expiry);
        assert_eq!(fixture.journal()?, original);
        assert!(
            fs::read(&marker)?.starts_with(b"{"),
            "save the unchanged plan"
        );

        age_file(&marker, HISTORY_COMPACTION_CHECK_INTERVAL)?;
        let after_expiry = "2020-01-03T00:00:00.001Z".parse()?;
        ledger.maintain_compaction_with_clock(&replay, || after_expiry);
        assert!(fixture.journal()?.len() < original.len());
        let compacted = Journal::replay_read_only(&ledger.paths.journal)?
            .reservations
            .map_err(|error| error.to_string())?;
        assert!(compacted.reservation(anchored).is_ok());
        assert!(compacted.reservation(expires).is_err());
        Ok(())
    }

    #[test]
    fn maintenance_reclaims_abandoned_temporary_files() -> Result<(), Box<dyn Error>> {
        assert_temporary_cleanup(|ledger| {
            let replay = Journal::replay_read_only(&ledger.paths.journal)?;
            ledger.maintain_compaction(&replay);
            Ok(())
        })
    }

    #[test]
    fn manual_compaction_reclaims_abandoned_temporary_files() -> Result<(), Box<dyn Error>> {
        assert_temporary_cleanup(|ledger| {
            assert!(matches!(
                ledger.compact_journal()?,
                JournalCompaction::Compacted { .. }
            ));
            Ok(())
        })
    }

    fn assert_temporary_cleanup(
        cleanup: impl FnOnce(&Ledger) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let directory = &fixture.ledger.paths.directory;
        let temporary_journal = || {
            directory.join(format!(
                "{JOURNAL_COMPACTION_TEMPORARY_FILE_NAME}.{}",
                Uuid::now_v7()
            ))
        };
        let temporary_checkpoint = || {
            directory.join(format!(
                "{REPLAY_CHECKPOINT_FILE_NAME}.{}.tmp",
                Uuid::now_v7()
            ))
        };
        let stale = temporary_journal();
        let sidecar = stale.with_added_extension("checkpoint");
        let orphaned =
            temporary_journal().with_added_extension(format!("checkpoint.{}.tmp", Uuid::now_v7()));
        let active = temporary_journal();
        let active_sidecar =
            active.with_added_extension(format!("checkpoint.{}.tmp", Uuid::now_v7()));
        let recent = temporary_journal();
        let bad_owner = temporary_journal();
        let bad_sidecar = bad_owner.with_added_extension("checkpoint");
        let stale_checkpoint = temporary_checkpoint();
        let live_checkpoint = temporary_checkpoint();
        let recent_checkpoint = temporary_checkpoint();
        fs::create_dir(&bad_owner)?;
        for path in [
            &stale,
            &sidecar,
            &orphaned,
            &active,
            &active_sidecar,
            &bad_sidecar,
            &stale_checkpoint,
            &live_checkpoint,
        ] {
            fs::write(path, b"temporary")?;
            age_file(path, JOURNAL_COMPACTION_TEMPORARY_GRACE)?;
        }
        fs::write(&recent, b"recent journal")?;
        fs::write(&recent_checkpoint, b"recent checkpoint")?;
        let journal_writer = File::open(&active)?;
        let checkpoint_writer = File::open(&live_checkpoint)?;
        journal_writer.try_lock()?;
        checkpoint_writer.try_lock()?;

        cleanup(&fixture.ledger)?;
        assert!(!stale.exists(), "remove the abandoned journal");
        assert!(
            !sidecar.exists(),
            "remove the abandoned journal's checkpoint"
        );
        assert!(
            !orphaned.exists(),
            "remove the abandoned checkpoint write without a journal"
        );
        assert!(active.exists(), "keep the locked temporary journal");
        assert!(
            active_sidecar.exists(),
            "keep the locked journal's checkpoint write"
        );
        assert!(recent.exists(), "keep the recent temporary journal");
        assert!(bad_owner.is_dir(), "keep the unexpected owner directory");
        assert!(
            bad_sidecar.exists(),
            "skip the sidecar with the unexpected owner"
        );
        assert!(
            !stale_checkpoint.exists(),
            "remove the abandoned replay checkpoint write"
        );
        assert!(
            live_checkpoint.exists(),
            "keep the locked replay checkpoint write"
        );
        assert!(
            recent_checkpoint.exists(),
            "keep the recent replay checkpoint write"
        );
        Ok(())
    }

    fn age_file(path: &Path, age: Duration) -> std::io::Result<()> {
        File::options().write(true).open(path)?.set_times(
            FileTimes::new().set_modified(SystemTime::now() - age - Duration::from_secs(1)),
        )
    }

    #[test]
    fn a_due_compaction_skips_a_held_lock_after_a_short_wait() -> Result<(), Box<dyn Error>> {
        let mut fixture = CompactionFixture::round_trip()?;
        let droppable = fixtures::superseded_bytes(&fixture.ledger)?;
        fixture.ledger.compaction_threshold_bytes = droppable;
        let original = fixture.journal()?;
        let _holder = MutationLock::acquire(
            &fixture.ledger.paths.lock,
            MUTATING_VERB_CONTENTION_TOLERANCE,
        )?;

        let work = WorkCounter::start();
        let started_at = Instant::now();
        let compaction = fixture.ledger.attempt_due_compaction(
            droppable,
            replays_agree,
            None,
            &RecordedAt::now(),
        )?;
        // The contention tolerance of a command is much longer than this limit.
        assert!(started_at.elapsed() < MUTATING_VERB_CONTENTION_TOLERANCE / 2);
        assert_eq!(work.finish().mutation_lock_waits, 1);
        assert_eq!(compaction, None);
        assert_eq!(fixture.journal()?, original);
        assert!(!fixture.ledger.paths.compaction_refusal.exists());
        Ok(())
    }

    #[test]
    fn a_due_compaction_skips_a_held_original_journal_lock_without_waiting()
    -> Result<(), Box<dyn Error>> {
        let mut fixture = CompactionFixture::round_trip()?;
        let droppable = fixtures::superseded_bytes(&fixture.ledger)?;
        fixture.ledger.compaction_threshold_bytes = droppable;
        let original = fixture.journal()?;
        let journal_path = fixture.ledger.paths.journal.clone();
        let (locked_sender, locked) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let holder = thread::spawn(move || -> std::io::Result<()> {
            // A replay checkpoint writer holds the journal it replays.
            let journal = File::open(journal_path)?;
            journal.lock()?;
            locked_sender.send(()).map_err(std::io::Error::other)?;
            let _ = released.recv_timeout(JOURNAL_LOCK_HOLD_LIMIT);
            Ok(())
        });
        locked.recv()?;

        let started_at = Instant::now();
        let compaction = fixture.ledger.attempt_due_compaction(
            droppable,
            replays_agree,
            None,
            &RecordedAt::now(),
        );
        let elapsed = started_at.elapsed();
        let _ = release.send(());
        holder
            .join()
            .map_err(|_| "the journal lock holder panicked")??;
        assert!(
            elapsed < Duration::from_secs(1),
            "automatic compaction waited {elapsed:?} for the original journal lock"
        );
        assert_eq!(compaction?, None);
        assert_eq!(fixture.journal()?, original);
        assert!(!fixture.ledger.paths.compaction_refusal.exists());
        Ok(())
    }

    /// A journal with due superseded records, their bytes, and an attempt that a held journal lock
    /// stopped at `failed_at`. The lock is free again.
    fn unpublished_attempt(
        failed_at: &RecordedAt,
    ) -> Result<(CompactionFixture, u64), Box<dyn Error>> {
        let mut fixture = CompactionFixture::round_trip()?;
        let droppable = fixtures::superseded_bytes(&fixture.ledger)?;
        fixture.ledger.compaction_threshold_bytes = droppable;
        let holder = File::open(&fixture.ledger.paths.journal)?;
        holder.lock()?;
        let compaction =
            fixture
                .ledger
                .attempt_due_compaction(droppable, replays_agree, None, failed_at)?;
        assert_eq!(compaction, None);
        Ok((fixture, droppable))
    }

    #[test]
    fn an_unpublished_attempt_holds_back_the_next_one() -> Result<(), Box<dyn Error>> {
        let failed_at = "2020-01-01T00:00:00.000Z".parse::<RecordedAt>()?;
        let (fixture, droppable) = unpublished_attempt(&failed_at)?;
        let original = fixture.journal()?;

        let compaction = fixture.ledger.attempt_due_compaction(
            droppable,
            replays_agree,
            None,
            &before_retry(&failed_at),
        )?;
        assert_eq!(compaction, None);
        assert_eq!(fixture.journal()?, original);
        Ok(())
    }

    #[test]
    fn an_unpublished_attempt_permits_the_next_one_after_the_interval() -> Result<(), Box<dyn Error>>
    {
        let failed_at = "2020-01-01T00:00:00.000Z".parse::<RecordedAt>()?;
        let (fixture, droppable) = unpublished_attempt(&failed_at)?;

        let retry_at = failed_at.later_by(COMPACTION_PUBLICATION_RETRY_INTERVAL);
        let compaction =
            fixture
                .ledger
                .attempt_due_compaction(droppable, replays_agree, None, &retry_at)?;
        assert!(matches!(
            compaction,
            Some(JournalCompaction::Compacted { .. })
        ));
        assert!(
            matches!(
                saved_result(&fixture.ledger)?,
                LastCompactionResult::Planned { .. }
            ),
            "the rewrite replaces the unpublished attempt"
        );
        Ok(())
    }

    /// A killed command runs no code after its plan. The panic of `kill` leaves
    /// `attempt_compaction` at the same place.
    #[test]
    fn a_killed_plan_holds_back_the_next_one_for_the_interval() -> Result<(), Box<dyn Error>> {
        let mut fixture = CompactionFixture::round_trip()?;
        let droppable = fixtures::superseded_bytes(&fixture.ledger)?;
        fixture.ledger.compaction_threshold_bytes = droppable;
        let ledger = &fixture.ledger;
        let original = fixture.journal()?;
        let killed_at = "2020-01-01T00:00:00.000Z".parse::<RecordedAt>()?;
        let kill = |_: &JournalReplay, _: &JournalReplay| -> bool {
            panic::resume_unwind(Box::new("kill the plan"))
        };

        let killed = panic::catch_unwind(AssertUnwindSafe(|| {
            ledger.attempt_due_compaction(droppable, kill, None, &killed_at)
        }));
        assert!(killed.is_err(), "the plan must stop before its end");
        assert_eq!(
            saved_result(ledger)?,
            LastCompactionResult::NotPublished {
                at: killed_at.clone(),
            }
        );

        let attempt =
            |now: RecordedAt| ledger.attempt_due_compaction(droppable, replays_agree, None, &now);
        assert_eq!(attempt(before_retry(&killed_at))?, None);
        assert_eq!(fixture.journal()?, original);
        assert!(matches!(
            attempt(killed_at.later_by(COMPACTION_PUBLICATION_RETRY_INTERVAL))?,
            Some(JournalCompaction::Compacted { .. })
        ));
        Ok(())
    }

    #[test]
    fn a_refused_compaction_waits_for_a_threshold_of_growth() -> Result<(), Box<dyn Error>> {
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let (renewal, _) = fixtures::renewal_and_observation(&events[..rejected])?;
        let mut fixture = CompactionFixture::holding(events[..rejected].to_vec())?;
        let droppable = fixtures::superseded_bytes(&fixture.ledger)?;
        fixture.ledger.compaction_threshold_bytes = droppable;
        let fixture = fixture;
        let ledger = &fixture.ledger;
        let original = fixture.journal()?;
        let disagree = |_: &JournalReplay, _: &JournalReplay| false;

        // Each attempt starts `COMPACTION_PUBLICATION_RETRY_INTERVAL` after the earlier one, so
        // only a `CompactionRefusalMarker` holds it back.
        let first = "2020-01-01T00:00:00.000Z".parse::<RecordedAt>()?;
        let second = first.later_by(COMPACTION_PUBLICATION_RETRY_INTERVAL);
        let third = second.later_by(COMPACTION_PUBLICATION_RETRY_INTERVAL);

        let refusal = ledger.attempt_due_compaction(droppable, disagree, None, &first);
        assert!(
            matches!(
                refusal,
                Err(JournalCompactionError::Refused(
                    _,
                    CompactionRefusal::ReplayMismatch
                ))
            ),
            "{refusal:?}"
        );
        assert_eq!(fixture.journal()?, original);
        Ledger::repair_projection(fixture.repository.path())?;
        assert!(!ledger.paths.compaction_refusal.exists());

        ledger
            .attempt_due_compaction(droppable, disagree, None, &second)
            .err()
            .ok_or("the disagreeing compaction completed")?;
        let refused = fs::metadata(&ledger.paths.journal)?;
        let marker = serde_json::from_slice::<CompactionRefusalMarker>(&fs::read(
            &ledger.paths.compaction_refusal,
        )?)?;
        assert_eq!(
            (marker.device, marker.inode, marker.end_offset),
            (refused.dev(), refused.ino(), refused.len())
        );
        assert_eq!(
            ledger.attempt_due_compaction(droppable, replays_agree, None, &third)?,
            None
        );
        assert_eq!(fixture.journal()?, original);

        let limit = refused.len() + droppable;
        let mut appends = 0;
        loop {
            fixtures::append(ledger, &renewal)?;
            appends += 1;
            let journal = fs::metadata(&ledger.paths.journal)?;
            if journal.ino() != refused.ino() {
                break;
            }
            assert!(
                journal.len() <= limit,
                "a journal grown to {} bytes, past {limit}, stayed uncompacted",
                journal.len()
            );
        }
        assert!(appends > 1, "one renewal outgrew the threshold");
        assert!(!ledger.paths.compaction_refusal.exists());
        assert_eq!(fixtures::superseded_bytes(ledger)?, 0);
        Ok(())
    }
}
