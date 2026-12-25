//! The compaction that rewrites the journal without superseded observations and expired history.

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::fs::File;
use std::fs::Metadata;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io::BufRead;
use std::io::BufReader;
use std::io::BufWriter;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

use serde::Serialize;
use uuid::Uuid;

use super::kept_history::KeptHistory;
use super::maintenance;
use super::operation_records;
use super::operation_records::OperationNames;
use super::operation_records::OperationRecords;
use super::operation_records::PlannedRecords;
use super::operation_records::PlannedRewrite;
use crate::ids::RecordedAt;
use crate::ids::RepoInstanceId;
use crate::ids::ReservationId;
use crate::ledger::constants::INSPECT_JOURNAL;
use crate::ledger::constants::JOURNAL_COMPACTION_TEMPORARY_FILE_NAME;
use crate::ledger::constants::MUTATING_VERB_CONTENTION_TOLERANCE;
use crate::ledger::constants::OPEN_JOURNAL_FOR_COMPACTION;
use crate::ledger::constants::READ_JOURNAL_FOR_COMPACTION;
use crate::ledger::constants::WRITE_COMPACTED_JOURNAL;
use crate::ledger::error::LedgerError;
use crate::ledger::handle::Ledger;
use crate::ledger::history;
use crate::ledger::history::ExpiredHistory;
use crate::ledger::history::RecordFacts;
use crate::ledger::history::RecordRetention;
use crate::ledger::identity;
use crate::ledger::journal::Journal;
use crate::ledger::journal::JournalEnding;
use crate::ledger::journal::JournalError;
use crate::ledger::journal::JournalReplay;
use crate::ledger::lock::MutationLock;
use crate::ledger::lock::MutationLockError;
use crate::ledger::preparation;
use crate::ledger::projection::Projection;
use crate::ledger::projection::ProjectionError;
use crate::ledger::replay_checkpoint;
use crate::ledger::replay_checkpoint::ReplayCheckpoint;
use crate::reservation::ReservationReplayError;
use crate::session::SessionCompactionFold;

/// What one journal compaction did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum JournalCompaction {
    /// No superseded observation or expired, unreferenced history can be removed.
    NothingToCompact,
    /// The journal was rewritten without superseded observations and expired, unreferenced history.
    Compacted {
        /// The records dropped.
        removed:    JournalRecords,
        /// The records the compacted journal holds.
        remaining:  JournalRecords,
        /// The same records for each operation, the operation with the most bytes first.
        operations: Vec<OperationRecords>,
    },
}

/// A number of journal records and their byte length, newlines included.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct JournalRecords {
    /// The number of records.
    pub(crate) records: u64,
    /// The byte length of the records.
    pub(crate) bytes:   u64,
}

impl JournalRecords {
    pub(super) const NONE: Self = Self {
        records: 0,
        bytes:   0,
    };

    /// The records that `replay` covers.
    fn replayed(replay: &JournalReplay) -> Self {
        Self {
            records: replay.record_count,
            bytes:   u64::from(replay.end_offset),
        }
    }

    /// Count one more record of `bytes`.
    pub(super) const fn add(&mut self, bytes: u64) {
        self.records += 1;
        self.bytes += bytes;
    }
}

/// Why a journal compaction did not complete.
#[derive(Debug)]
pub(crate) enum JournalCompactionError {
    /// The ledger could not be locked, read, or written. The journal is untouched unless the
    /// failure followed the rename that replaces it.
    Ledger(LedgerError),
    /// The journal's replay does not permit a rewrite, and the journal is untouched.
    Refused(PathBuf, CompactionRefusal),
}

/// A journal that compaction declines to rewrite.
#[derive(Debug)]
pub(crate) enum CompactionRefusal {
    /// Reservation replay rejects a record, so no fold confirms what the rewrite must preserve.
    ReservationReplay(ReservationReplayError),
    /// A record names a repository other than the ledger's.
    RepositoryValidation(LedgerError),
    /// Bytes follow the journal's final newline.
    IncompleteFinalRecord,
    /// The compacted journal replays to a different reservation set, coordination record list,
    /// repository set, or generation than the journal it would replace.
    ReplayMismatch,
}

/// A boundary around the two publications that make a compacted journal visible, where a test
/// observes lock-free reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PublicationBoundary {
    /// The compacted journal is written and verified, and the ledger still shows the original.
    BeforeProjection,
    /// The compacted journal's projection sits beside the original journal.
    BeforeRename,
    /// The compacted journal and its projection are both published.
    AfterRename,
}

/// What a compaction plan reads from a journal, before it finds the expired history.
struct JournalReading {
    /// The replay of the whole journal.
    replay:            JournalReplay,
    /// The facts of each complete record, in append order.
    records:           Vec<RecordFacts>,
    /// The name of each operation in `records`.
    operation_names:   OperationNames,
    /// Whether each record stays when the rewrite removes only superseded observations.
    extent_retentions: Vec<RecordRetention>,
    /// The last selected reservation of each session.
    session_roots:     BTreeSet<ReservationId>,
}

/// A journal's replay and the records its compaction keeps.
struct CompactionPlan {
    /// The replay of the whole journal.
    replay:          JournalReplay,
    /// Whether the rewrite keeps each complete record of the journal, in append order.
    retentions:      Vec<RecordRetention>,
    /// The original byte and record counts, before pruning its expected fold.
    original:        JournalRecords,
    /// The expired reservations that the plan removes.
    removed:         BTreeSet<ReservationId>,
    /// What the plan does with the records, and why it keeps some.
    planned_records: PlannedRecords,
}

/// A plan to replace the journal, or none because a replacement frees too few bytes.
enum CompactionPlanning {
    Rewrite(Box<CompactionPlan>),
    /// The counts of the records, with the ones that a replacement can remove.
    Unchanged(PlannedRecords),
}

/// A verified rewrite bound to the exact journal file it replaces.
pub(super) struct PreparedJournalCompaction {
    source:            Metadata,
    /// The open journal file. While it is open, no later journal file can get the same inode.
    _source_file:      File,
    /// Byte length actually read and verified, including appends racing the source metadata read.
    source_end:        u64,
    /// The expired reservations that the rewrite removes. A new record that names one of them
    /// requires a new plan.
    removed:           BTreeSet<ReservationId>,
    journal_path:      PathBuf,
    checkpoint_path:   PathBuf,
    temporary_file:    File,
    pub(super) replay: JournalReplay,
    pub(super) result: JournalCompaction,
}

/// Whether the journal has a verified rewrite ready for publication.
pub(super) enum CompactionPreparation {
    /// A rewrite of this journal file frees fewer bytes than the caller needs, or none.
    Unchanged(Metadata),
    /// A verified replacement bound to its source journal.
    Ready(Box<PreparedJournalCompaction>),
}

/// The result of preparing an explicit compaction before publication.
enum ExplicitCompactionPreparation {
    Prepared(CompactionPreparation),
    IncompleteFinalRecord,
}

/// Whether a compaction holds the locks for the publication of its rewrite.
enum PublicationLocking {
    /// The compaction holds both locks and can publish.
    Locked(MutationLock, OriginalJournalLock),
    /// A new record requires a new plan, so the compaction holds no lock.
    PlanAgain,
}

/// The lock on the journal file that a compaction replaces. A replay checkpoint writer takes the
/// same lock, so no replay of that file publishes a checkpoint while the compaction publishes.
pub(super) struct OriginalJournalLock {
    _journal: File,
}

/// Whether a compaction holds the [`OriginalJournalLock`] without waiting.
pub(super) enum OriginalJournalLockAttempt {
    /// The compaction holds the lock and can publish.
    Acquired(OriginalJournalLock),
    /// A replay checkpoint writer holds the lock.
    Busy,
}

impl OriginalJournalLock {
    /// Wait until no replay checkpoint writer holds the journal at `journal_path`, then lock it.
    fn acquire(journal_path: &Path) -> Result<Self, LedgerError> {
        let journal = File::open(journal_path).map_err(LedgerError::io_at(
            OPEN_JOURNAL_FOR_COMPACTION,
            journal_path,
        ))?;
        journal.lock().map_err(LedgerError::io_at(
            "lock the journal for compaction",
            journal_path,
        ))?;
        Ok(Self { _journal: journal })
    }

    /// Lock the journal at `journal_path` without waiting.
    pub(super) fn try_acquire(
        journal_path: &Path,
    ) -> Result<OriginalJournalLockAttempt, LedgerError> {
        let journal = File::open(journal_path).map_err(LedgerError::io_at(
            OPEN_JOURNAL_FOR_COMPACTION,
            journal_path,
        ))?;
        match journal.try_lock() {
            Ok(()) => Ok(OriginalJournalLockAttempt::Acquired(Self {
                _journal: journal,
            })),
            Err(TryLockError::WouldBlock) => Ok(OriginalJournalLockAttempt::Busy),
            Err(TryLockError::Error(error)) => Err(LedgerError::io(
                "lock the journal for compaction",
                journal_path,
                error,
            )),
        }
    }
}

impl PreparedJournalCompaction {
    /// Include only the newly committed tail while holding the mutation lock.
    ///
    /// The result is the same as if the rewrite was published before the tail was appended. That
    /// is not possible when the tail names a removed reservation, so the rewrite then needs a new
    /// plan.
    pub(super) fn include_committed_tail(
        &mut self,
        path: &Path,
    ) -> Result<bool, JournalCompactionError> {
        if self.still_current(path)? {
            return Ok(true);
        }
        let mut source = fs::File::open(path).map_err(LedgerError::io_at(
            "open the journal to read its new records",
            path,
        ))?;
        let current = source
            .metadata()
            .map_err(LedgerError::io_at(INSPECT_JOURNAL, path))?;
        if current.dev() != self.source.dev()
            || current.ino() != self.source.ino()
            || current.len() < self.source_end
        {
            return Ok(false);
        }
        source
            .seek(SeekFrom::Start(self.source_end))
            .map_err(LedgerError::io_at("seek to the new journal records", path))?;
        let mut appended = Vec::new();
        source
            .read_to_end(&mut appended)
            .map_err(LedgerError::io_at("read the new journal records", path))?;
        if history::records_name_any(&appended, &self.removed) {
            return Ok(false);
        }
        let mut kept = Vec::new();
        let (replay, ending) = std::mem::replace(&mut self.replay, JournalReplay::empty())
            .extended_over_reader(&mut appended.as_slice(), path, |event, bytes| {
                kept.push(
                    operation_records::operation_name(&event.operation).map(|name| (name, bytes)),
                );
            })
            .map_err(JournalError::at(path))?;
        if ending == JournalEnding::IncompleteRecord {
            return Err(JournalCompactionError::Refused(
                path.to_owned(),
                CompactionRefusal::IncompleteFinalRecord,
            ));
        }
        if let Err(error) = &replay.reservations {
            return Err(JournalCompactionError::Refused(
                path.to_owned(),
                CompactionRefusal::ReservationReplay(error.clone()),
            ));
        }
        let kept = kept
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| LedgerError::JournalEncoding(path.to_owned(), error))?;
        let mut replacement = OpenOptions::new()
            .append(true)
            .open(&self.journal_path)
            .map_err(LedgerError::io_at(
                "open the compacted journal for append",
                &self.journal_path,
            ))?;
        replacement
            .write_all(&appended)
            .map_err(LedgerError::io_at(
                "append to the compacted journal",
                &self.journal_path,
            ))?;
        replacement.sync_all().map_err(LedgerError::io_at(
            "sync the compacted journal",
            &self.journal_path,
        ))?;
        if let JournalCompaction::Compacted {
            remaining,
            operations,
            ..
        } = &mut self.result
        {
            *remaining = JournalRecords::replayed(&replay);
            operation_records::add_kept_records(operations, kept);
        }
        self.replay = replay;
        // The checkpoint still certifies its unchanged prefix. Its reader advances this tail.
        self.source_end = current.len();
        self.source = current;
        Ok(true)
    }

    /// Store the replay checkpoint of the `compacted` replay beside the compacted journal. A
    /// compaction without a checkpoint is still correct, so a failed store does not stop it.
    fn store_checkpoint(
        &self,
        repo_instance_id: RepoInstanceId,
        compacted: &JournalReplay,
        last_record: &[u8],
    ) -> Result<(), LedgerError> {
        let journal = self.temporary_file.metadata().map_err(LedgerError::io_at(
            "inspect the compacted journal",
            &self.journal_path,
        ))?;
        std::mem::drop(
            ReplayCheckpoint::new(&self.checkpoint_path, repo_instance_id).store_for_journal_file(
                compacted,
                &journal,
                last_record,
            ),
        );
        Ok(())
    }

    fn still_current(&self, path: &Path) -> Result<bool, LedgerError> {
        let current = fs::metadata(path).map_err(LedgerError::io_at(INSPECT_JOURNAL, path))?;
        let stamp = |metadata: &Metadata| {
            (
                metadata.dev(),
                metadata.ino(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec(),
            )
        };
        Ok(self.source_end == current.len() && stamp(&self.source) == stamp(&current))
    }
}

impl Drop for PreparedJournalCompaction {
    fn drop(&mut self) {
        std::mem::drop(fs::remove_file(&self.journal_path));
        std::mem::drop(fs::remove_file(&self.checkpoint_path));
    }
}

impl Ledger {
    /// Rewrite the journal without superseded observations and expired, unreferenced history,
    /// preparing the rewrite before taking the mutation lock for publication.
    ///
    /// Replays the whole journal, writes the kept records to a temporary file, replays that file,
    /// and refuses unless both replays agree. Then stores the replay checkpoint for the temporary
    /// file, publishes its projection, and renames it over the journal. The projection publishes
    /// first because lock-free readers replay the journal and then read the projection: a reader
    /// of the original journal meets the new projection as one behind its replay, a rebuild to do,
    /// where the reverse order would show a reader of the compacted journal the original
    /// projection, ahead of its replay.
    pub(crate) fn compact_journal(&self) -> Result<JournalCompaction, JournalCompactionError> {
        self.compact_journal_observing(|_| {})
    }

    /// [`Self::compact_journal`], calling `at_boundary` at each [`PublicationBoundary`] it
    /// reaches.
    fn compact_journal_observing(
        &self,
        mut at_boundary: impl FnMut(PublicationBoundary),
    ) -> Result<JournalCompaction, JournalCompactionError> {
        self.require_existing()?;
        self.remove_abandoned_compaction_files()
            .map_err(LedgerError::io_at(
                "list abandoned compaction files",
                &self.paths.directory,
            ))?;
        let repo_instance_id = identity::read_repo_instance_id(&self.paths.repo_instance_id)?;
        let now = RecordedAt::now();
        loop {
            let (lock, preparation) = self.prepare_explicit_compaction(|| {
                self.prepare_compaction(repo_instance_id, replays_agree, &now, 0)
            })?;
            let CompactionPreparation::Ready(mut prepared) = preparation else {
                return Ok(JournalCompaction::NothingToCompact);
            };
            let PublicationLocking::Locked(lock, original_journal) =
                self.lock_original_journal(lock, &mut prepared)?
            else {
                continue;
            };
            let published = self.publish_compacted(
                &prepared,
                original_journal,
                repo_instance_id,
                &mut at_boundary,
            );
            // Release the lock before the prepared replay is freed.
            std::mem::drop(lock);
            return published.map(|()| prepared.result.clone());
        }
    }

    /// Lock the original journal for the publication of `prepared`, and return that lock with the
    /// mutation lock. A new record can require a new plan.
    ///
    /// A replay checkpoint writer can hold the journal for a complete replay. The wait for it
    /// releases the mutation lock, so that other commands can continue. The rewrite then includes
    /// the records that they appended.
    fn lock_original_journal(
        &self,
        mut lock: MutationLock,
        prepared: &mut PreparedJournalCompaction,
    ) -> Result<PublicationLocking, JournalCompactionError> {
        let journal = &self.paths.journal;
        loop {
            if let OriginalJournalLockAttempt::Acquired(original_journal) =
                OriginalJournalLock::try_acquire(journal)?
            {
                return Ok(PublicationLocking::Locked(lock, original_journal));
            }
            std::mem::drop(lock);
            std::mem::drop(OriginalJournalLock::acquire(journal)?);
            lock = MutationLock::acquire(&self.paths.lock, MUTATING_VERB_CONTENTION_TOLERANCE)?;
            if !prepared.include_committed_tail(journal)? {
                return Ok(PublicationLocking::PlanAgain);
            }
        }
    }

    /// Prepare a rewrite and return it with the mutation lock.
    ///
    /// An unlocked read can see an append in progress. When the lock shows that the append is now
    /// complete, release the lock and prepare again. A record that is still incomplete refuses the
    /// compaction.
    fn prepare_explicit_compaction(
        &self,
        mut prepare: impl FnMut() -> Result<CompactionPreparation, JournalCompactionError>,
    ) -> Result<(MutationLock, CompactionPreparation), JournalCompactionError> {
        let (lock, (), preparation) = preparation::prepare_with_lock(
            &self.paths.lock,
            MUTATING_VERB_CONTENTION_TOLERANCE,
            (),
            |()| match prepare() {
                Err(JournalCompactionError::Refused(
                    _,
                    CompactionRefusal::IncompleteFinalRecord,
                )) => Ok(ExplicitCompactionPreparation::IncompleteFinalRecord),
                result => result.map(ExplicitCompactionPreparation::Prepared),
            },
            |(), preparation| match preparation {
                ExplicitCompactionPreparation::Prepared(CompactionPreparation::Ready(prepared)) => {
                    prepared.include_committed_tail(&self.paths.journal)
                },
                ExplicitCompactionPreparation::Prepared(CompactionPreparation::Unchanged(_)) => {
                    Ok(true)
                },
                ExplicitCompactionPreparation::IncompleteFinalRecord => {
                    Ok(self.journal_ending()? == JournalEnding::IncompleteRecord)
                },
            },
        )?;
        match preparation {
            ExplicitCompactionPreparation::Prepared(prepared) => Ok((lock, prepared)),
            ExplicitCompactionPreparation::IncompleteFinalRecord => {
                Err(JournalCompactionError::Refused(
                    self.paths.journal.clone(),
                    CompactionRefusal::IncompleteFinalRecord,
                ))
            },
        }
    }

    /// How the journal ends, from its last byte.
    fn journal_ending(&self) -> Result<JournalEnding, LedgerError> {
        let path = &self.paths.journal;
        let journal =
            File::open(path).map_err(LedgerError::io_at(OPEN_JOURNAL_FOR_COMPACTION, path))?;
        let length = journal
            .metadata()
            .map_err(LedgerError::io_at(INSPECT_JOURNAL, path))?
            .len();
        let Some(last_offset) = length.checked_sub(1) else {
            return Ok(JournalEnding::CompleteRecord);
        };
        let mut last_byte = [0];
        journal
            .read_exact_at(&mut last_byte, last_offset)
            .map_err(LedgerError::io_at(READ_JOURNAL_FOR_COMPACTION, path))?;
        Ok(if last_byte == *b"\n" {
            JournalEnding::CompleteRecord
        } else {
            JournalEnding::IncompleteRecord
        })
    }

    /// Read, prune, write and verify a rewrite without owning the mutation lock. A rewrite that
    /// frees no bytes, or fewer than `minimum_freed_bytes`, writes no journal.
    ///
    /// Each complete plan of the current journal file stores its counts
    /// ([`Self::record_operations`]).
    ///
    /// The journal is read two times, first to plan and then to copy the kept records. Each read
    /// holds one record in memory at a time.
    pub(super) fn prepare_compaction(
        &self,
        repo_instance_id: RepoInstanceId,
        agree: fn(&JournalReplay, &JournalReplay) -> bool,
        now: &RecordedAt,
        minimum_freed_bytes: u64,
    ) -> Result<CompactionPreparation, JournalCompactionError> {
        let path = &self.paths.journal;
        let mut journal = BufReader::new(
            File::open(path).map_err(LedgerError::io_at(OPEN_JOURNAL_FOR_COMPACTION, path))?,
        );
        let source = journal
            .get_ref()
            .metadata()
            .map_err(LedgerError::io_at(INSPECT_JOURNAL, path))?;
        let compaction_planning = CompactionPlan::of(
            &mut journal,
            repo_instance_id,
            now,
            &self.paths.repository_root,
            path,
            minimum_freed_bytes,
        )?;
        let (planned_rewrite, planned_records) = compaction_planning.planned_records();
        self.record_operations(&source, now, planned_rewrite, planned_records);
        let CompactionPlanning::Rewrite(plan) = compaction_planning else {
            return Ok(CompactionPreparation::Unchanged(source));
        };
        let CompactionPlan {
            replay: original_replay,
            retentions,
            original,
            removed,
            planned_records,
        } = *plan;
        let (journal_path, temporary_file) = self.create_compacted_journal()?;
        let checkpoint_path = journal_path.with_added_extension("checkpoint");
        let source_file = journal
            .get_ref()
            .try_clone()
            .map_err(LedgerError::io_at("keep the journal open", path))?;
        let mut prepared = PreparedJournalCompaction {
            source,
            _source_file: source_file,
            source_end: original.bytes,
            removed,
            journal_path,
            checkpoint_path,
            temporary_file,
            replay: JournalReplay::empty(),
            result: JournalCompaction::NothingToCompact,
        };
        prepared.temporary_file.lock().map_err(LedgerError::io_at(
            "lock the compacted journal",
            &prepared.journal_path,
        ))?;
        journal
            .rewind()
            .map_err(LedgerError::io_at(READ_JOURNAL_FOR_COMPACTION, path))?;
        let temporary_file = &prepared.temporary_file;
        let last_record = write_kept_records(
            &retentions,
            &mut journal,
            path,
            temporary_file,
            &prepared.journal_path,
        )?;
        temporary_file.sync_all().map_err(LedgerError::io_at(
            "sync the compacted journal",
            &prepared.journal_path,
        ))?;
        let compacted = Journal::replay_read_only(&prepared.journal_path)?;
        let kept_records = retentions
            .iter()
            .filter(|retention| matches!(retention, RecordRetention::Keep))
            .count();
        if !agree(&original_replay, &compacted)
            || usize::try_from(compacted.record_count) != Ok(kept_records)
        {
            return Err(JournalCompactionError::Refused(
                path.to_owned(),
                CompactionRefusal::ReplayMismatch,
            ));
        }
        // The checkpoint encodes the compacted replay. Free the original replay first.
        drop(original_replay);
        prepared.store_checkpoint(repo_instance_id, &compacted, &last_record)?;
        let remaining = JournalRecords::replayed(&compacted);
        prepared.result = JournalCompaction::Compacted {
            removed: JournalRecords {
                records: original.records - remaining.records,
                bytes:   original.bytes - remaining.bytes,
            },
            remaining,
            operations: planned_records.operations,
        };
        prepared.replay = compacted;
        Ok(CompactionPreparation::Ready(Box::new(prepared)))
    }

    /// Create a new uniquely named file for a compacted journal.
    fn create_compacted_journal(&self) -> Result<(PathBuf, File), LedgerError> {
        let path = self.paths.directory.join(format!(
            "{JOURNAL_COMPACTION_TEMPORARY_FILE_NAME}.{}",
            Uuid::now_v7()
        ));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(LedgerError::io_at("create the compacted journal", &path))?;
        Ok((path, file))
    }

    /// Publish an already verified rewrite while its source file is still current.
    ///
    /// `original_journal` holds the source file, so a replay of it finishes publishing its
    /// checkpoint before either rename, and none starts until both renames are done.
    pub(super) fn publish_compacted(
        &self,
        prepared: &PreparedJournalCompaction,
        original_journal: OriginalJournalLock,
        repo_instance_id: RepoInstanceId,
        at_boundary: &mut impl FnMut(PublicationBoundary),
    ) -> Result<(), JournalCompactionError> {
        if prepared.checkpoint_path.is_file() {
            let publication = fs::rename(&prepared.checkpoint_path, &self.paths.replay_checkpoint);
            replay_checkpoint::mark_store_result(&self.paths.replay_checkpoint, &publication);
            publication.map_err(LedgerError::io_at(
                "publish the compacted replay checkpoint",
                &self.paths.replay_checkpoint,
            ))?;
        }
        at_boundary(PublicationBoundary::BeforeProjection);
        Projection::from_replay(repo_instance_id, &prepared.replay)
            .publish(&self.paths.directory, &self.paths.projection)?;
        fs::File::open(&self.paths.directory)
            .and_then(|directory| directory.sync_all())
            .map_err(LedgerError::io_at(
                "sync the ledger directory",
                &self.paths.directory,
            ))?;
        at_boundary(PublicationBoundary::BeforeRename);
        fs::rename(&prepared.journal_path, &self.paths.journal).map_err(LedgerError::io_at(
            "publish the compacted journal",
            &self.paths.journal,
        ))?;
        fs::File::open(&self.paths.directory)
            .and_then(|directory| directory.sync_all())
            .map_err(LedgerError::io_at(
                "sync the ledger directory",
                &self.paths.directory,
            ))?;
        at_boundary(PublicationBoundary::AfterRename);
        std::mem::drop(original_journal);
        std::mem::drop(maintenance::remove_refusal(&self.paths.compaction_refusal));
        Ok(())
    }
}

impl CompactionPlanning {
    /// What the plan does with the journal and with its records.
    fn planned_records(&self) -> (PlannedRewrite, &PlannedRecords) {
        match self {
            Self::Rewrite(plan) => (PlannedRewrite::Started, &plan.planned_records),
            Self::Unchanged(planned_records) => (PlannedRewrite::TooFewBytes, planned_records),
        }
    }
}

impl JournalReading {
    /// Read `journal` to its end and keep only the [`RecordFacts`] of each record.
    fn of(
        journal: &mut impl BufRead,
        repo_instance_id: RepoInstanceId,
        path: &Path,
    ) -> Result<Self, JournalCompactionError> {
        let mut session_fold = SessionCompactionFold::default();
        let mut records = Vec::new();
        let mut operation_names = OperationNames::default();
        let (replay, ending) = JournalReplay::empty()
            .extended_over_reader(journal, path, |event, bytes| {
                session_fold.observe(event);
                records.push(
                    operation_names
                        .observe(&event.operation)
                        .and_then(|()| RecordFacts::of(event, bytes)),
                );
            })
            .map_err(JournalError::at(path))?;
        if let Err(error) = &replay.reservations {
            return Err(JournalCompactionError::Refused(
                path.to_owned(),
                CompactionRefusal::ReservationReplay(error.clone()),
            ));
        }
        identity::validate_journal_repository(path, repo_instance_id, &replay).map_err(
            |error| {
                JournalCompactionError::Refused(
                    path.to_owned(),
                    CompactionRefusal::RepositoryValidation(error),
                )
            },
        )?;
        if ending == JournalEnding::IncompleteRecord {
            return Err(JournalCompactionError::Refused(
                path.to_owned(),
                CompactionRefusal::IncompleteFinalRecord,
            ));
        }
        let records = records
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| LedgerError::JournalEncoding(path.to_owned(), error))?;
        let roots = session_fold.into_roots();
        let extent_retentions = records
            .iter()
            .zip(0_u64..)
            .enumerate()
            .map(|(index, (record, ordinal))| {
                let observation = record.is_merge_extent_observation();
                if roots.retirements.contains(&index)
                    || replay.superseded.keeps(ordinal, observation)
                {
                    RecordRetention::Keep
                } else {
                    RecordRetention::Remove
                }
            })
            .collect::<Vec<_>>();
        Ok(Self {
            replay,
            records,
            operation_names,
            extent_retentions,
            session_roots: roots.reservations,
        })
    }
}

impl CompactionPlan {
    /// Plan a replacement when it frees at least one byte and at least `minimum_freed_bytes`.
    ///
    /// Reads `journal` to its end and keeps only the [`RecordFacts`] of each record.
    fn of(
        journal: &mut impl BufRead,
        repo_instance_id: RepoInstanceId,
        now: &RecordedAt,
        repository_root: &Path,
        path: &Path,
        minimum_freed_bytes: u64,
    ) -> Result<CompactionPlanning, JournalCompactionError> {
        let JournalReading {
            mut replay,
            records,
            operation_names,
            extent_retentions,
            session_roots,
        } = JournalReading::of(journal, repo_instance_id, path)?;
        let expired = ExpiredHistory::of(
            &replay,
            &records,
            &extent_retentions,
            now,
            repository_root,
            &session_roots,
        )
        .map_err(|error| LedgerError::JournalEncoding(path.to_owned(), error))?;
        let original = JournalRecords::replayed(&replay);
        let retentions = extent_retentions
            .into_iter()
            .enumerate()
            .map(|(ordinal, extent)| {
                if expired.keeps(ordinal) {
                    extent
                } else {
                    RecordRetention::Remove
                }
            })
            .collect::<Vec<_>>();
        let planned_records = PlannedRecords {
            operations:   operation_names.count(&records, &retentions),
            kept_history: KeptHistory::of(&records, &retentions, &expired),
        };
        let freed_bytes = planned_records
            .operations
            .iter()
            .map(|operation| operation.removed.bytes)
            .sum::<u64>();
        if freed_bytes == 0 || freed_bytes < minimum_freed_bytes {
            return Ok(CompactionPlanning::Unchanged(planned_records));
        }
        expired
            .prune(&mut replay)
            .map_err(|error| LedgerError::JournalEncoding(path.to_owned(), error))?;
        Ok(CompactionPlanning::Rewrite(Box::new(Self {
            replay,
            retentions,
            original,
            removed: expired.into_ids(),
            planned_records,
        })))
    }
}

/// Copy each record that `retentions` keeps from `journal` to `compacted`, byte for byte, and give
/// the last one, newline included. The paths name the files in an error.
///
/// The copy stops after the last planned record, so it leaves out a record appended after the plan.
fn write_kept_records(
    retentions: &[RecordRetention],
    journal: &mut impl BufRead,
    path: &Path,
    compacted: impl Write,
    compacted_path: &Path,
) -> Result<Vec<u8>, LedgerError> {
    let mut compacted = BufWriter::new(compacted);
    let mut record = Vec::new();
    let mut last_record = Vec::new();
    for retention in retentions {
        record.clear();
        journal
            .read_until(b'\n', &mut record)
            .map_err(LedgerError::io_at(READ_JOURNAL_FOR_COMPACTION, path))?;
        if matches!(retention, RecordRetention::Keep) {
            compacted
                .write_all(&record)
                .map_err(LedgerError::io_at(WRITE_COMPACTED_JOURNAL, compacted_path))?;
            std::mem::swap(&mut record, &mut last_record);
        }
    }
    compacted
        .flush()
        .map_err(LedgerError::io_at(WRITE_COMPACTED_JOURNAL, compacted_path))?;
    Ok(last_record)
}

/// Whether `compacted` replays to everything `original` does: its reservations, coordination
/// records, repositories, and generation.
pub(super) fn replays_agree(original: &JournalReplay, compacted: &JournalReplay) -> bool {
    original.reservations == compacted.reservations
        && original.finished_history == compacted.finished_history
        && original.coordination_events == compacted.coordination_events
        && original.repositories == compacted.repositories
        && original.generation == compacted.generation
}

impl Display for JournalCompactionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ledger(error) => write!(formatter, "journal compaction failed: {error}"),
            Self::Refused(path, refusal) => write!(
                formatter,
                "journal compaction refused for {}: {refusal}. The journal is unchanged.",
                path.display()
            ),
        }
    }
}

impl Error for JournalCompactionError {}

impl Display for CompactionRefusal {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReservationReplay(error) => {
                write!(formatter, "reservation replay rejects a record: {error}")
            },
            Self::RepositoryValidation(error) => error.fmt(formatter),
            Self::IncompleteFinalRecord => {
                formatter.write_str("bytes follow the journal's final newline")
            },
            Self::ReplayMismatch => formatter
                .write_str("the compacted journal replays differently from the original journal"),
        }
    }
}

impl From<LedgerError> for JournalCompactionError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

impl From<JournalError> for JournalCompactionError {
    fn from(error: JournalError) -> Self { Self::Ledger(LedgerError::from(error)) }
}

impl From<MutationLockError> for JournalCompactionError {
    fn from(error: MutationLockError) -> Self { Self::Ledger(LedgerError::from(error)) }
}

impl From<ProjectionError> for JournalCompactionError {
    fn from(error: ProjectionError) -> Self { Self::Ledger(LedgerError::from(error)) }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::error::Error;
    use std::fs;
    use std::fs::File;
    use std::io::Write;
    use std::num::TryFromIntError;
    use std::ops::RangeInclusive;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::sync::Barrier;
    use std::thread;
    use std::time::Duration;

    use serde_json::Value;

    use super::CompactionPlan;
    use super::CompactionPlanning;
    use super::CompactionPreparation;
    use super::CompactionRefusal;
    use super::JOURNAL_COMPACTION_TEMPORARY_FILE_NAME;
    use super::JournalCompaction;
    use super::JournalCompactionError;
    use super::Ledger;
    use super::LedgerError;
    use super::MUTATING_VERB_CONTENTION_TOLERANCE;
    use super::OriginalJournalLock;
    use super::PlannedRecords;
    use super::PublicationBoundary;
    use super::PublicationLocking;
    use super::replays_agree;
    use super::write_kept_records;
    use crate::answer::ConflictAuthorization;
    use crate::ids::CoordinationRunId;
    use crate::ids::EventId;
    use crate::ids::ProjectionGeneration;
    use crate::ids::RecordedAt;
    use crate::ids::RepoInstanceId;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger::LedgerReconciliationOutcome;
    use crate::ledger::ReconciliationValidation;
    use crate::ledger::WorktreeContext;
    use crate::ledger::compaction::fixtures;
    use crate::ledger::compaction::fixtures::CompactionFixture;
    use crate::ledger::compaction::fixtures::HistoryRecords;
    use crate::ledger::compaction::fixtures::Neighbors;
    use crate::ledger::compaction::fixtures::PLAN_DELAY;
    use crate::ledger::compaction::fixtures::RootCase;
    use crate::ledger::compaction::fixtures::empty_extent;
    use crate::ledger::compaction::maintenance;
    use crate::ledger::constants::REPLAY_CHECKPOINT_STORE_FAILURE_FILE_NAME;
    use crate::ledger::journal;
    use crate::ledger::journal::Journal;
    use crate::ledger::journal::JournalEvent;
    use crate::ledger::journal::JournalOperation;
    use crate::ledger::journal::JournalReplay;
    use crate::ledger::lock::MutationLock;
    use crate::ledger::projection;
    use crate::ledger::projection::ProjectionError;
    use crate::ledger::replay_checkpoint::ReplayCheckpoint;
    use crate::reservation::RetainedReservationSet;

    /// The merge extent observations inserted into each generated journal, before reservation
    /// replay rejects some of them.
    const GENERATED_OBSERVATIONS: usize = 12;
    /// The seeds of the generated journals.
    const GENERATED_SEEDS: RangeInclusive<u64> = 1..=8;
    /// The claims of the fold sequence: one released reservation that the last record names, and
    /// one active reservation.
    const FOLD_CLAIMS: &[&str] = &["released", "active"];
    /// The claims of the round-trip sequence. An open incursion names `entrant` and `released`.
    const ROUND_TRIP_CLAIMS: &[&str] = &["released", "active", "entrant"];
    /// The kept claims where current observations connect all the history to the sequence.
    const ROUND_TRIP_AND_HISTORY: &[&str] = &[
        "first history",
        "second history",
        "released",
        "active",
        "entrant",
    ];
    /// The one seed whose journal connects nothing to `first history`: later observations supersede
    /// each one that connects it.
    const SEED_WITHOUT_FIRST_HISTORY: u64 = 7;
    /// How long a test waits for a compaction to release the mutation lock. A correct compaction
    /// releases it at once.
    const MUTATION_LOCK_RELEASE_LIMIT: Duration = Duration::from_secs(5);
    /// The renewals one thread appends while another appends observations and compacts.
    const RACING_RENEWALS: usize = 10;
    /// The compactions that run while renewals append, each after one superseding observation.
    const RACING_COMPACTIONS: usize = 5;

    #[test]
    fn refusal_reports_the_cause_and_journal_state() {
        let path = Path::new("/ledger/journal.ndjson");
        let validation = LedgerError::InvalidRepositoryTrunk("empty".to_owned());
        let expected = format!(
            "journal compaction refused for {}: {validation}. The journal is unchanged.",
            path.display()
        );
        assert_eq!(
            JournalCompactionError::Refused(
                path.to_owned(),
                CompactionRefusal::RepositoryValidation(validation)
            )
            .to_string(),
            expected
        );
        assert_eq!(
            JournalCompactionError::Refused(
                path.to_owned(),
                CompactionRefusal::IncompleteFinalRecord
            )
            .to_string(),
            "journal compaction refused for /ledger/journal.ndjson: bytes follow the journal's final newline. The journal is unchanged."
        );
        let error = JournalCompactionError::Refused(
            "/ledger/journal.ndjson".into(),
            CompactionRefusal::ReplayMismatch,
        );
        assert_eq!(
            error.to_string(),
            "journal compaction refused for /ledger/journal.ndjson: the compacted journal replays differently from the original journal. The journal is unchanged."
        );
    }

    #[test]
    fn expired_finished_history_compacts_without_superseded_extents() -> Result<(), Box<dyn Error>>
    {
        let (events, expired, live) = fixtures::finished_history_events()?;
        let mut fixture = CompactionFixture::holding(events)?;
        fixture.ledger.compaction_threshold_bytes = 1;
        assert_eq!(fixtures::superseded_bytes(&fixture.ledger)?, 0);
        let before = fixture.journal()?.len();
        fixtures::append(
            &fixture.ledger,
            &JournalOperation::Renew {
                reservation_id: live,
            },
        )?;
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        let retained = replay.reservations?;
        assert!(
            retained.reservation(expired).is_err(),
            "expired finished reservation leaves the fold"
        );
        assert!(
            retained.reservation(live).is_ok(),
            "live reservation survives"
        );
        assert!(
            fixture.journal()?.len() < before,
            "the journal shrinks without superseded extents"
        );
        let checkpoint = Journal::replay_read_only_from_checkpoint(
            &fixture.ledger.paths.journal,
            &ReplayCheckpoint::new(
                &fixture.ledger.paths.replay_checkpoint,
                fixture.repo_instance_id,
            ),
        )?;
        assert!(checkpoint.reservations?.reservation(expired).is_err());
        Ok(())
    }

    #[test]
    fn history_pruning_keeps_live_edge_proofs_open_alerts_and_recent_dispositions()
    -> Result<(), Box<dyn Error>> {
        let template = journal::fold_sequence_events()?
            .into_iter()
            .find(|event| matches!(event.operation, JournalOperation::Claim { .. }))
            .ok_or("claim fixture")?;
        let predecessor = ReservationId::new();
        let alert = ReservationId::new();
        let recent = ReservationId::new();
        let live = ReservationId::new();
        let expired = ReservationId::new();
        let old = "2020-01-01T00:00:00.000Z".parse::<RecordedAt>()?;
        let mut events = Vec::new();
        for id in [predecessor, alert, recent, live, expired] {
            let mut claim = template.clone();
            claim.at = if id == recent {
                crate::ids::RecordedAt::now()
            } else {
                old.clone()
            };
            claim.event_id = EventId::new();
            if let JournalOperation::Claim {
                reservation_id,
                authorization,
                ..
            } = &mut claim.operation
            {
                *reservation_id = id;
                **authorization = ConflictAuthorization::NoConflict;
            }
            events.push(claim);
            if id == live {
                continue;
            }
            if id == predecessor || id == alert {
                for value in [
                    serde_json::json!({"op":"checkpoint","reservation_id":id,"protected_tip":"2222222222222222222222222222222222222222","trunk_snapshot":"1111111111111111111111111111111111111111"}),
                    serde_json::json!({"op":"evidence_revalidated","reservation_id":id,"status":serde_json::json!({"status":"integrated","trunk_oid":"1111111111111111111111111111111111111111"}),"edit_blocking_status":"clear"}),
                ] {
                    let mut event = template.clone();
                    event.at = old.clone();
                    event.event_id = EventId::new();
                    event.operation = fixtures::operation(&value)?;
                    events.push(event);
                }
            }
            let mut release = template.clone();
            release.at = if id == recent {
                crate::ids::RecordedAt::now()
            } else {
                old.clone()
            };
            release.event_id = EventId::new();
            release.operation = fixtures::operation(
                &serde_json::json!({"op":"release","reservation_id":id,"disposition":if id == predecessor || id == alert { serde_json::json!({"kind":"integrated"}) } else { serde_json::json!({"kind":"retired_orphan","evidence":"finished audit fixture"}) }}),
            )?;
            events.push(release);
            if id == alert {
                let mut lost = events.last().ok_or("release fixture")?.clone();
                lost.event_id = EventId::new();
                lost.operation = fixtures::operation(
                    &serde_json::json!({"op":"evidence_revalidated","reservation_id":id,"status":{"status":"not_integrated"},"edit_blocking_status":"clear"}),
                )?;
                events.push(lost);
            }
        }
        let mut sequence = template;
        sequence.operation = fixtures::operation(
            &serde_json::json!({"op":"sequence","predecessor":predecessor,"successor":live,"edge_id":crate::ids::EdgeId::new(),"scopes":[{"path":"src","kind":"tree"}],"reason":"preserve predecessor proof"}),
        )?;
        events.push(sequence);
        for (index, event) in events.iter_mut().enumerate() {
            event.projection_generation = ProjectionGeneration::from(u64::try_from(index)? + 1);
        }
        let fixture = CompactionFixture::holding(events)?;
        let before = Journal::replay_read_only(&fixture.ledger.paths.journal)?.reservations?;
        fixture.ledger.compact_journal()?;
        let after = Journal::replay_read_only(&fixture.ledger.paths.journal)?.reservations?;
        assert!(after.reservation(expired).is_err());
        for id in [predecessor, alert, recent, live] {
            assert_eq!(
                after.reservation(id)?,
                before.reservation(id)?,
                "retained dependency keeps all historical integration witnesses and scoped-patch evidence"
            );
        }
        Ok(())
    }

    #[test]
    fn compaction_keeps_the_retirement_of_the_last_selected_reservation()
    -> Result<(), Box<dyn Error>> {
        let template = journal::fold_sequence_events()?
            .into_iter()
            .find(|event| matches!(event.operation, JournalOperation::Claim { .. }))
            .ok_or("claim fixture")?;
        let session = "compaction-session".parse()?;
        let first = ReservationId::new();
        let released = ReservationId::new();
        let expired = ReservationId::new();
        let old: RecordedAt = "2020-01-01T00:00:00.000Z".parse()?;
        let mut events = Vec::new();
        for id in [first, released, expired] {
            let mut operation = template.operation.clone();
            if let JournalOperation::Claim {
                reservation_id,
                authorization,
                ..
            } = &mut operation
            {
                *reservation_id = id;
                **authorization = ConflictAuthorization::NoConflict;
            }
            let owner = (id == first).then(|| Clone::clone(&session));
            let mut claim = crate::session::with_test_harness_session(owner, || {
                JournalEvent::for_operation(
                    template.actor.clone(),
                    ProjectionGeneration::from(0),
                    operation,
                )
            });
            claim.at = old.clone();
            events.push(claim);
            if id == first {
                continue;
            }
            if id == released {
                let mut selected = template.clone();
                selected.event_id = EventId::new();
                selected.operation = JournalOperation::SelectSessionReservation {
                    session_id:     session.clone(),
                    reservation_id: id,
                };
                events.push(selected);
            }
            let mut release = template.clone();
            release.event_id = EventId::new();
            release.at = old.clone();
            release.operation = fixtures::operation(&serde_json::json!({
                "op": "release", "reservation_id": id,
                "disposition": {"kind": "retired_orphan", "evidence": "expired fixture"}
            }))?;
            events.push(release);
        }
        let mut anchor = template;
        anchor.event_id = EventId::new();
        anchor.operation = JournalOperation::Renew {
            reservation_id: first,
        };
        events.push(anchor);
        for (index, event) in events.iter_mut().enumerate() {
            event.projection_generation = ProjectionGeneration::from(u64::try_from(index)? + 1);
        }
        let fixture = CompactionFixture::holding(events)?;
        fixture.ledger.compact_journal()?;
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        let reservations = replay.reservations?;
        assert!(reservations.reservation(first).is_ok());
        assert!(reservations.reservation(released).is_ok());
        assert!(reservations.reservation(expired).is_err());
        assert!(replay.coordination_events.iter().any(|event| matches!(
            &event.operation,
            JournalOperation::SelectSessionReservation { reservation_id, .. } if *reservation_id == released
        )));
        Ok(())
    }

    #[test]
    fn expired_empty_outstanding_checkpoint_keeps_its_recovery_evidence()
    -> Result<(), Box<dyn Error>> {
        let mut claim = journal::fold_sequence_events()?
            .into_iter()
            .find(|event| matches!(event.operation, JournalOperation::Claim { .. }))
            .ok_or("claim fixture")?;
        claim.at = "2020-01-01T00:00:00.000Z".parse()?;
        let outstanding = ReservationId::new();
        if let JournalOperation::Claim {
            reservation_id,
            authorization,
            ..
        } = &mut claim.operation
        {
            *reservation_id = outstanding;
            **authorization = ConflictAuthorization::NoConflict;
        }
        let mut checkpoint = claim.clone();
        checkpoint.event_id = EventId::new();
        checkpoint.operation = fixtures::operation(
            &serde_json::json!({"op":"checkpoint", "reservation_id":outstanding, "protected_tip":"2222222222222222222222222222222222222222", "trunk_snapshot":"1111111111111111111111111111111111111111"}),
        )?;
        let mut observed = claim.clone();
        observed.event_id = EventId::new();
        observed.operation = fixtures::operation(
            &serde_json::json!({"op":"merge_extent_observed", "reservation_id":outstanding, "extent":empty_extent(), "run_status":"ended"}),
        )?;
        let mut anchor = claim.clone();
        anchor.at = RecordedAt::now();
        anchor.event_id = EventId::new();
        if let JournalOperation::Claim { reservation_id, .. } = &mut anchor.operation {
            *reservation_id = ReservationId::new();
        }
        let mut events = vec![claim, checkpoint, observed, anchor];
        for (index, event) in events.iter_mut().enumerate() {
            event.projection_generation = ProjectionGeneration::from(u64::try_from(index)? + 1);
        }
        let fixture = CompactionFixture::holding(events)?;
        let before = Journal::replay_read_only(&fixture.ledger.paths.journal)?.reservations?;
        assert!(before.reservation(outstanding)?.is_terminal());
        fixture.ledger.compact_journal()?;
        let after = Journal::replay_read_only(&fixture.ledger.paths.journal)?.reservations?;
        assert_eq!(
            after.reservation(outstanding)?,
            before.reservation(outstanding)?,
            "an orphan alert can still need an outstanding checkpoint's protected tip"
        );
        Ok(())
    }

    #[test]
    fn each_root_keeps_expired_history() -> Result<(), Box<dyn Error>> {
        let records = HistoryRecords::new()?;
        let neighbors = Neighbors::new(&records)?;
        for RootCase {
            cause,
            with_root,
            without_root,
        } in fixtures::root_cases(&records)?
        {
            assert_eq!(
                removed_records(&records, neighbors.around(&with_root))?,
                neighbors.unneeded.len(),
                "{cause} keeps its records"
            );
            assert_eq!(
                removed_records(&records, neighbors.around(&without_root))?,
                neighbors.unneeded.len() + without_root.len(),
                "nothing but {cause} keeps the records"
            );
        }
        Ok(())
    }

    #[test]
    fn a_later_selection_or_a_clear_ends_the_retention() -> Result<(), Box<dyn Error>> {
        let records = HistoryRecords::new()?;
        assert_removals(&records, selection_journals(&records)?)
    }

    #[test]
    fn a_record_that_names_no_reservation_stays() -> Result<(), Box<dyn Error>> {
        let records = HistoryRecords::new()?;
        assert_removals(&records, [no_reservation_journal(&records)?])
    }

    #[test]
    fn the_last_record_keeps_its_expired_reservation() -> Result<(), Box<dyn Error>> {
        let records = HistoryRecords::new()?;
        assert_removals(&records, last_record_journals(&records)?)
    }

    #[test]
    fn a_chain_of_records_keeps_a_reservation_that_no_root_names() -> Result<(), Box<dyn Error>> {
        let records = HistoryRecords::new()?;
        assert_removals(&records, chain_journals(&records)?)
    }

    fn assert_removals(
        records: &HistoryRecords,
        journals: impl IntoIterator<Item = HistoryJournal>,
    ) -> Result<(), Box<dyn Error>> {
        for journal in journals {
            assert_eq!(
                removed_records(records, journal.events)?,
                journal.removed_records,
                "{}",
                journal.case
            );
        }
        Ok(())
    }

    #[test]
    fn only_a_current_observation_connects_reservations() -> Result<(), Box<dyn Error>> {
        assert_kept_claims(&observation_claims(&HistoryRecords::new()?)?)
    }

    #[test]
    fn each_sequence_keeps_its_fixed_set_of_reservations() -> Result<(), Box<dyn Error>> {
        assert_kept_claims(&sequence_claims(&HistoryRecords::new()?)?)
    }

    /// Fails one time, with each case whose plan keeps other claims.
    fn assert_kept_claims(cases: &[KeptClaims]) -> Result<(), Box<dyn Error>> {
        let mut mismatches = Vec::new();
        for case in cases {
            let expected = case.kept.iter().copied().collect::<BTreeSet<_>>();
            for plan_time in &case.plan_times {
                let found = case.found_at(plan_time)?;
                if found != expected {
                    mismatches.push(format!(
                        "{} at {plan_time:?}: expected {expected:?}, found {found:?}",
                        case.case
                    ));
                }
            }
        }
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
        Ok(())
    }

    /// A journal, and the claims that a plan keeps at each of its times.
    struct KeptClaims {
        /// What the journal shows.
        case:       String,
        events:     Vec<JournalEvent>,
        plan_times: Vec<RecordedAt>,
        /// A name for each claimed reservation, in the order of the claims.
        claims:     Vec<&'static str>,
        /// The names of the claims that the plan keeps.
        kept:       &'static [&'static str],
    }

    impl KeptClaims {
        /// The names of the claims that a plan at `now` does not remove.
        fn found_at(&self, now: &RecordedAt) -> Result<BTreeSet<&'static str>, Box<dyn Error>> {
            let claimed = claimed_reservations(&self.events);
            assert_eq!(
                claimed.len(),
                self.claims.len(),
                "{}: each claim has a name",
                self.case
            );
            let (repository, journal, _) = fixtures::repository_journal(self.events.clone())?;
            let removed = match plan_of(&journal, repository, now)? {
                CompactionPlanning::Rewrite(plan) => plan.removed,
                CompactionPlanning::Unchanged(_) => BTreeSet::new(),
            };
            Ok(claimed
                .iter()
                .zip(&self.claims)
                .filter(|(id, _)| !removed.contains(*id))
                .map(|(_, name)| *name)
                .collect())
        }
    }

    fn observation_claims(records: &HistoryRecords) -> Result<[KeptClaims; 2], Box<dyn Error>> {
        let [live, old] = [(); 2].map(|()| ReservationId::new());
        let plan_times = vec![records.later_by(PLAN_DELAY)];
        Ok([
            KeptClaims {
                case:       "a superseded observation connects no reservations".to_owned(),
                events:     observation_journal(records, live, old, &[live, old])?,
                plan_times: plan_times.clone(),
                claims:     vec!["old", "live"],
                kept:       &["live"],
            },
            KeptClaims {
                case: "a current observation connects its reservations".to_owned(),
                events: observation_journal(records, live, old, &[])?,
                plan_times,
                claims: vec!["old", "live"],
                kept: &["old", "live"],
            },
        ])
    }

    /// Each of the [`sequence_journals`] alone, and after history that the generated observations
    /// can name.
    fn sequence_claims(records: &HistoryRecords) -> Result<Vec<KeptClaims>, Box<dyn Error>> {
        let now = RecordedAt::now();
        let plan_times = vec![now.clone(), now.later_by(PLAN_DELAY)];
        let history = [
            records.finished(ReservationId::new())?,
            records.finished(ReservationId::new())?,
        ]
        .concat();
        let unneeded = records.finished(ReservationId::new())?;
        let sequences = sequences();
        let alone = sequence_journals(&[])?;
        let after_history = sequence_journals(&history)?;
        assert_eq!(
            [alone.len(), after_history.len()],
            [sequences.len(); 2],
            "each sequence has a fixed set"
        );
        let mut cases = Vec::new();
        for (sequence, (alone, after_history)) in
            sequences.iter().zip(alone.into_iter().zip(after_history))
        {
            cases.push(KeptClaims {
                case:       format!("{} alone", sequence.name),
                events:     alone,
                plan_times: plan_times.clone(),
                claims:     sequence.claims.to_vec(),
                kept:       sequence.claims,
            });
            cases.push(KeptClaims {
                case:       format!("{} after history", sequence.name),
                events:     [unneeded.as_slice(), &after_history].concat(),
                plan_times: plan_times.clone(),
                claims:     [
                    &["unneeded", "first history", "second history"][..],
                    sequence.claims,
                ]
                .concat(),
                kept:       sequence.kept_after_history,
            });
        }
        Ok(cases)
    }

    #[test]
    fn compaction_preserves_the_first_terminal_observation_clock() -> Result<(), Box<dyn Error>> {
        let mut claim = journal::fold_sequence_events()?
            .into_iter()
            .find(|event| matches!(event.operation, JournalOperation::Claim { .. }))
            .ok_or("claim fixture")?;
        let id = ReservationId::new();
        if let JournalOperation::Claim {
            reservation_id,
            authorization,
            ..
        } = &mut claim.operation
        {
            *reservation_id = id;
            **authorization = ConflictAuthorization::NoConflict;
        }
        let mut events = vec![claim.clone()];
        let mut checkpoint = claim.clone();
        checkpoint.event_id = EventId::new();
        checkpoint.operation = fixtures::operation(
            &serde_json::json!({"op":"checkpoint", "reservation_id":id, "protected_tip":"2222222222222222222222222222222222222222", "trunk_snapshot":"1111111111111111111111111111111111111111"}),
        )?;
        events.push(checkpoint);
        for at in [
            "2020-01-01T00:00:00.000Z".parse()?,
            crate::ids::RecordedAt::now(),
            crate::ids::RecordedAt::now(),
        ] {
            let mut observed = claim.clone();
            observed.at = at;
            observed.event_id = EventId::new();
            observed.operation = fixtures::operation(
                &serde_json::json!({"op":"merge_extent_observed", "reservation_id":id, "extent":empty_extent(), "run_status":"ended"}),
            )?;
            events.push(observed);
        }
        // The final record keeps this endpoint as the generation anchor, despite its age.
        for (index, event) in events.iter_mut().enumerate() {
            event.projection_generation = ProjectionGeneration::from(u64::try_from(index)? + 1);
        }
        let fixture = CompactionFixture::holding(events)?;
        let before = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        assert!(
            before
                .finished_history
                .expired(&crate::ids::RecordedAt::now())
                .contains(&id)
        );
        assert!(matches!(
            fixture.ledger.compact_journal()?,
            JournalCompaction::Compacted { .. }
        ));
        let after = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        assert_eq!(before.finished_history, after.finished_history);
        assert_eq!(after.superseded.droppable_bytes, 0);
        assert!(after.record_count < before.record_count);
        Ok(())
    }

    #[test]
    fn compaction_preserves_every_replay_output() -> Result<(), Box<dyn Error>> {
        let repository = RepoInstanceId::new();
        let mut compacted_journals = 0;

        for mut events in sequence_journals(&[])? {
            fixtures::name_repository(&mut events, repository);
            let (bytes, _) = fixtures::journal_bytes(&events)?;
            let CompactionPlanning::Rewrite(plan) =
                plan_of(&bytes, repository, &RecordedAt::now())?
            else {
                assert_eq!(fixtures::superseded_record_bytes(&events)?, 0);
                continue;
            };
            let kept = kept_bytes(&plan, &bytes)?;
            let (compacted, _) = JournalReplay::empty().extended_over(&kept)?;

            assert_eq!(compacted.reservations, plan.replay.reservations);
            assert_eq!(
                compacted.coordination_events,
                plan.replay.coordination_events
            );
            assert_eq!(compacted.repositories, plan.replay.repositories);
            assert_eq!(compacted.generation, plan.replay.generation);
            assert!(is_line_subsequence(&kept, &bytes));
            compacted_journals += 1;
        }
        assert!(
            compacted_journals > 1,
            "the round-trip and generated journals supersede observations"
        );
        Ok(())
    }

    #[test]
    fn an_event_after_compaction_preparation_invalidates_the_rewrite() -> Result<(), Box<dyn Error>>
    {
        let fixture = CompactionFixture::round_trip()?;
        let CompactionPreparation::Ready(prepared) = fixture.ledger.prepare_compaction(
            fixture.repo_instance_id,
            replays_agree,
            &RecordedAt::now(),
            0,
        )?
        else {
            return Err("round-trip fixture must supersede observations".into());
        };
        let CompactionPreparation::Ready(overlapping) = fixture.ledger.prepare_compaction(
            fixture.repo_instance_id,
            replays_agree,
            &RecordedAt::now(),
            0,
        )?
        else {
            return Err("round-trip fixture must still supersede observations".into());
        };
        let events = journal::complete_record_events(&fixture.journal()?)?;
        let (renewal, _) = fixtures::renewal_and_observation(&events)?;
        let appended = fixtures::append(&fixture.ledger, &renewal)?;
        assert!(
            !prepared.still_current(&fixture.ledger.paths.journal)?,
            "a rewrite prepared before the append must not replace its journal"
        );
        drop(prepared);
        assert!(
            overlapping.checkpoint_path.is_file(),
            "discarding one preparation must leave the other's checkpoint intact"
        );
        drop(overlapping);
        fixture.ledger.compact_journal()?;
        assert!(
            journal::complete_record_events(&fixture.journal()?)?
                .iter()
                .any(|event| event.event_id == appended),
            "re-preparation must retain the intervening event"
        );
        Ok(())
    }

    #[test]
    fn a_second_compaction_drops_nothing() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let original = fixture.journal()?;
        let JournalCompaction::Compacted {
            removed, remaining, ..
        } = fixture.ledger.compact_journal()?
        else {
            return Err("the round-trip sequence supersedes two observations".into());
        };
        let compacted = fixture.journal()?;
        let inode = fs::metadata(&fixture.ledger.paths.journal)?.ino();

        assert_eq!(removed.records, 2);
        assert_eq!(
            removed.bytes + remaining.bytes,
            u64::try_from(original.len())?
        );
        assert_eq!(remaining.bytes, u64::try_from(compacted.len())?);
        assert_eq!(
            fixture.ledger.compact_journal()?,
            JournalCompaction::NothingToCompact
        );
        assert_eq!(fixture.journal()?, compacted);
        assert_eq!(fs::metadata(&fixture.ledger.paths.journal)?.ino(), inode);
        Ok(())
    }

    #[test]
    fn compaction_refusals_name_the_original_journal() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let path = fixture.ledger.journal_path();
        let original = fixture.journal()?;
        let prepare = |id, agree| {
            fixture
                .ledger
                .prepare_compaction(id, agree, &RecordedAt::now(), 0)
                .err()
                .ok_or("expected compaction refusal")
        };
        let validation = prepare(RepoInstanceId::new(), replays_agree)?;
        let JournalCompactionError::Refused(_, CompactionRefusal::RepositoryValidation(cause)) =
            &validation
        else {
            return Err("expected repository validation failure".into());
        };
        assert_eq!(
            validation.to_string(),
            format!(
                "journal compaction refused for {}: {cause}. The journal is unchanged.",
                path.display()
            )
        );
        let mismatch = prepare(fixture.repo_instance_id, |_, _| false)?;
        assert_eq!(
            mismatch.to_string(),
            format!(
                "journal compaction refused for {}: the compacted journal replays differently from the original journal. The journal is unchanged.",
                path.display()
            )
        );
        assert_eq!(fixture.journal()?, original);
        fs::write(path, [original.as_slice(), b"{"].concat())?;
        let incomplete = prepare(fixture.repo_instance_id, replays_agree)?;
        assert_eq!(
            incomplete.to_string(),
            format!(
                "journal compaction refused for {}: bytes follow the journal's final newline. The journal is unchanged.",
                path.display()
            )
        );
        Ok(())
    }

    #[test]
    fn a_journal_whose_replay_fails_is_never_compacted() -> Result<(), Box<dyn Error>> {
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        assert!(fixtures::superseded_record_bytes(&events)? > 0);
        let fixture = CompactionFixture::holding(events.clone())?;
        let original = fixture.journal()?;

        let refusal = fixture.ledger.compact_journal();
        let Err(
            error @ JournalCompactionError::Refused(_, CompactionRefusal::ReservationReplay(cause)),
        ) = &refusal
        else {
            return Err(format!("expected reservation refusal: {refusal:?}").into());
        };
        assert_eq!(
            error.to_string(),
            format!(
                "journal compaction refused for {}: reservation replay rejects a record: {cause}. The journal is unchanged.",
                fixture.ledger.paths.journal.display()
            )
        );
        assert!(
            matches!(
                refusal,
                Err(JournalCompactionError::Refused(
                    _,
                    CompactionRefusal::ReservationReplay(_)
                ))
            ),
            "{refusal:?}"
        );
        assert_eq!(fixture.journal()?, original);
        assert!(
            !fixture
                .ledger
                .paths
                .directory
                .join(JOURNAL_COMPACTION_TEMPORARY_FILE_NAME)
                .exists()
        );

        let mut accepted = events[..rejected].to_vec();
        let repository = RepoInstanceId::new();
        fixtures::name_repository(&mut accepted, repository);
        let (bytes, _) = fixtures::journal_bytes(&accepted)?;
        let incomplete = [bytes.as_slice(), b"{\"schema_version\""].concat();
        assert!(matches!(
            plan_of(&incomplete, repository, &RecordedAt::now()),
            Err(JournalCompactionError::Refused(
                _,
                CompactionRefusal::IncompleteFinalRecord
            ))
        ));
        assert!(matches!(
            plan_of(&bytes, RepoInstanceId::new(), &RecordedAt::now()),
            Err(JournalCompactionError::Refused(
                _,
                CompactionRefusal::RepositoryValidation(_)
            ))
        ));
        Ok(())
    }

    #[test]
    fn superseded_bytes_equal_the_bytes_compaction_removes() -> Result<(), Box<dyn Error>> {
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let mut events = events[..rejected].to_vec();
        let repository = RepoInstanceId::new();
        fixtures::name_repository(&mut events, repository);
        let (bytes, record_ends) = fixtures::journal_bytes(&events)?;
        let removed_bytes = |journal: &[u8]| -> Result<u64, Box<dyn Error>> {
            let kept = match plan_of(journal, repository, &RecordedAt::now())? {
                CompactionPlanning::Rewrite(plan) => kept_bytes(&plan, journal)?.len(),
                CompactionPlanning::Unchanged(_) => journal.len(),
            };
            Ok(u64::try_from(journal.len() - kept)?)
        };

        for (length, record_end) in record_ends.iter().enumerate() {
            assert_eq!(
                removed_bytes(&bytes[..*record_end])?,
                fixtures::superseded_record_bytes(&events[..length])?
            );
        }
        let removed = removed_bytes(&bytes)?;
        assert!(removed > 0, "the sequence supersedes an observation");
        for record_end in record_ends {
            let (checkpointed, appended) = bytes.split_at(record_end);
            let (checkpointed, _) = JournalReplay::empty().extended_over(checkpointed)?;
            let decoded =
                serde_json::from_slice::<JournalReplay>(&serde_json::to_vec(&checkpointed)?)?;
            let (resumed, _) = decoded.extended_over(appended)?;

            assert_eq!(resumed.superseded.droppable_bytes, removed);
        }
        Ok(())
    }

    #[test]
    fn pruning_equals_removing_the_entries_from_the_wire_form() -> Result<(), Box<dyn Error>> {
        let (claims, expired, live) = fixtures::finished_history_events()?;
        let scopes = serde_json::json!([{"kind": "file", "path": "shared.rs"}]);
        let mut events = Vec::new();
        for claim_or_release in claims {
            events.push(claim_or_release.clone());
            let JournalOperation::Claim { reservation_id, .. } = &claim_or_release.operation else {
                continue;
            };
            let incident_id = EventId::new();
            for operation in [
                serde_json::json!({
                    "op": "incursion", "incident_id": incident_id,
                    "reservation_id": reservation_id,
                    // A holder that is not in the journal adds no dependency between reservations.
                    "blocked_paths": [{"path": "entered.rs", "holders": [ReservationId::new()]}],
                }),
                serde_json::json!({"op": "resolve_incursion", "incident_id": incident_id}),
                answer_naming(*reservation_id, &scopes),
            ] {
                let mut event = claim_or_release.clone();
                event.event_id = EventId::new();
                event.operation = fixtures::operation(&operation)?;
                events.push(event);
            }
        }
        let (repository, bytes, _) = fixtures::repository_journal(events)?;
        let CompactionPlanning::Rewrite(plan) = plan_of(&bytes, repository, &RecordedAt::now())?
        else {
            return Err("expired history must plan a rewrite".into());
        };
        assert_eq!(plan.removed, BTreeSet::from([expired]));

        let (whole, _) = JournalReplay::empty().extended_over(&bytes)?;
        let mut wire = serde_json::to_value(whole.reservations?)?;
        for field in ["reservations", "incursion_incidents", "answer_records"] {
            let entries = wire[field].as_array_mut().ok_or("wire entries")?;
            assert_eq!(entries.len(), 2, "{field}");
            entries.retain(|entry| !entry.to_string().contains(&expired.to_string()));
            assert_eq!(entries.len(), 1, "{field}");
            assert!(
                entries[0].to_string().contains(&live.to_string()),
                "{field}"
            );
        }
        assert_eq!(
            plan.replay.reservations,
            Ok(serde_json::from_value::<RetainedReservationSet>(wire)?)
        );
        Ok(())
    }

    #[test]
    fn the_copy_leaves_out_a_record_appended_after_the_plan() -> Result<(), Box<dyn Error>> {
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let mut events = events[..rejected].to_vec();
        let repository = RepoInstanceId::new();
        fixtures::name_repository(&mut events, repository);
        let (bytes, record_ends) = fixtures::journal_bytes(&events)?;
        let CompactionPlanning::Rewrite(plan) = plan_of(&bytes, repository, &RecordedAt::now())?
        else {
            return Err("the round-trip sequence supersedes two observations".into());
        };
        let appended = [bytes.as_slice(), &bytes[..record_ends[1]]].concat();

        assert_eq!(kept_bytes(&plan, &appended)?, kept_bytes(&plan, &bytes)?);
        Ok(())
    }

    #[test]
    fn removable_bytes_leave_out_the_freed_records_with_no_single_owner()
    -> Result<(), Box<dyn Error>> {
        let (mut events, expired, _) = fixtures::finished_history_events()?;
        let scopes = serde_json::json!([{"kind": "file", "path": "shared.rs"}]);
        let unowned = [
            serde_json::json!({
                "op": "overlap_refused", "verb": "check", "scopes": scopes,
                "holders": [{"reservation_id": expired, "scopes": scopes}],
            }),
            answer_naming(expired, &scopes),
        ];
        // Put the records after the claim that they name.
        for operation in &unowned {
            let mut event = events[0].clone();
            event.event_id = EventId::new();
            event.operation = fixtures::operation(operation)?;
            events.insert(1, event);
        }
        let (repository, bytes, record_ends) = fixtures::repository_journal(events)?;
        let (replay, _) = JournalReplay::empty().extended_over(&bytes)?;
        let now = RecordedAt::now();
        let counted = maintenance::removable_bytes(&replay, &replay.finished_history.expired(&now));
        let CompactionPlanning::Rewrite(plan) = plan_of(&bytes, repository, &now)? else {
            return Err("expired history must plan a rewrite".into());
        };

        let unowned_bytes = record_ends[1 + unowned.len()] - record_ends[1];
        assert_eq!(
            u64::try_from(bytes.len() - kept_bytes(&plan, &bytes)?.len())?,
            counted + u64::try_from(unowned_bytes)?
        );
        Ok(())
    }

    #[test]
    fn a_rewrite_that_removes_history_includes_only_a_tail_that_does_not_name_it()
    -> Result<(), Box<dyn Error>> {
        let (events, expired, live) = fixtures::finished_history_events()?;
        let fixture = CompactionFixture::holding(events)?;
        let path = &fixture.ledger.paths.journal;
        let CompactionPreparation::Ready(mut prepared) = fixture.ledger.prepare_compaction(
            fixture.repo_instance_id,
            replays_agree,
            &RecordedAt::now(),
            0,
        )?
        else {
            return Err("expired history must prepare a rewrite".into());
        };
        let renewal = |reservation_id| JournalOperation::Renew { reservation_id };

        fixtures::append(&fixture.ledger, &renewal(live))?;
        assert!(prepared.include_committed_tail(path)?);
        let rewritten = Journal::replay_read_only(&prepared.journal_path)?;
        assert!(replays_agree(&prepared.replay, &rewritten));
        assert_eq!(rewritten.end_offset, prepared.replay.end_offset);
        assert!(rewritten.reservations?.reservation(expired).is_err());

        fixtures::append(&fixture.ledger, &renewal(expired))?;
        assert!(!prepared.include_committed_tail(path)?);
        Ok(())
    }

    #[test]
    fn compaction_names_the_journal_for_a_corrupt_tail() -> Result<(), Box<dyn Error>> {
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let (_, observation) = fixtures::renewal_and_observation(&events[..rejected])?;
        let fixture = CompactionFixture::holding(events[..rejected].to_vec())?;
        fixtures::append(&fixture.ledger, &observation)?;
        fixtures::append(&fixture.ledger, &observation)?;
        let CompactionPreparation::Ready(mut prepared) = fixture.ledger.prepare_compaction(
            fixture.repo_instance_id,
            replays_agree,
            &RecordedAt::now(),
            0,
        )?
        else {
            return Err("superseded observations must prepare a rewrite".into());
        };
        let path = &fixture.ledger.paths.journal;
        let line = prepared.replay.record_count + 1;
        fs::OpenOptions::new()
            .append(true)
            .open(path)?
            .write_all(b"\n")?;
        let error = prepared
            .include_committed_tail(path)
            .err()
            .ok_or("a blank record must stop compaction")?;
        assert_eq!(
            error.to_string(),
            format!(
                "journal compaction failed: journal replay failed: journal record {line} is corrupt at {}: blank journal record",
                path.display()
            )
        );
        Ok(())
    }

    #[test]
    fn compaction_keeps_appends_that_arrive_after_its_prefix_was_verified()
    -> Result<(), Box<dyn Error>> {
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let (renewal, observation) = fixtures::renewal_and_observation(&events[..rejected])?;
        let fixture = CompactionFixture::holding(events[..rejected].to_vec())?;
        fixtures::append(&fixture.ledger, &observation)?;
        fixtures::append(&fixture.ledger, &observation)?;
        let CompactionPreparation::Ready(mut prepared) = fixture.ledger.prepare_compaction(
            fixture.repo_instance_id,
            replays_agree,
            &RecordedAt::now(),
            0,
        )?
        else {
            return Err("superseded observations must prepare a rewrite".into());
        };
        let appended = (0..RACING_RENEWALS)
            .map(|_| fixtures::append(&fixture.ledger, &renewal))
            .collect::<Result<BTreeSet<_>, _>>()?;
        let lock = MutationLock::acquire(
            &fixture.ledger.paths.lock,
            MUTATING_VERB_CONTENTION_TOLERANCE,
        )?;
        assert!(prepared.include_committed_tail(&fixture.ledger.paths.journal)?);
        let failure_marker = fixture
            .ledger
            .paths
            .directory
            .join(REPLAY_CHECKPOINT_STORE_FAILURE_FILE_NAME);
        File::create(&failure_marker)?;
        fixture.ledger.publish_compacted(
            &prepared,
            OriginalJournalLock::acquire(&fixture.ledger.paths.journal)?,
            fixture.repo_instance_id,
            &mut |_| {},
        )?;
        drop(lock);
        assert!(!failure_marker.exists());
        let survivors = journal::complete_record_events(&fixture.journal()?)?
            .into_iter()
            .map(|event| event.event_id)
            .collect::<BTreeSet<_>>();
        assert!(appended.is_subset(&survivors));
        fixture.ledger.read_validated_journal()?;
        let checkpoint = ReplayCheckpoint::new(
            &fixture.ledger.paths.replay_checkpoint,
            fixture.repo_instance_id,
        );
        let resumed =
            Journal::replay_read_only_from_checkpoint(&fixture.ledger.paths.journal, &checkpoint)?;
        let whole = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        assert!(replays_agree(&whole, &resumed));
        assert_eq!(whole.end_offset, resumed.end_offset);
        Ok(())
    }

    #[test]
    fn automatic_compaction_includes_an_append_during_verification() -> Result<(), Box<dyn Error>> {
        thread_local! {
            static APPEND: std::cell::RefCell<(std::path::PathBuf, Vec<u8>)> =
                const { std::cell::RefCell::new((std::path::PathBuf::new(), Vec::new())) };
        }
        fn agree_and_append(original: &JournalReplay, compacted: &JournalReplay) -> bool {
            APPEND.with(|append| {
                let append = append.borrow();
                let result = fs::OpenOptions::new()
                    .append(true)
                    .open(&append.0)
                    .and_then(|mut file| file.write_all(&append.1));
                assert!(result.is_ok(), "racing append: {result:?}");
            });
            replays_agree(original, compacted)
        }
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let (renewal, observation) = fixtures::renewal_and_observation(&events[..rejected])?;
        let mut fixture = CompactionFixture::holding(events[..rejected].to_vec())?;
        fixtures::append(&fixture.ledger, &observation)?;
        fixtures::append(&fixture.ledger, &observation)?;
        let mut event = events[0].clone();
        event.actor.repository = fixture.repo_instance_id;
        event.event_id = EventId::new();
        event.operation = renewal;
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        event.projection_generation = ProjectionGeneration::from(u64::from(replay.generation) + 1);
        let mut bytes = serde_json::to_vec(&event)?;
        bytes.push(b'\n');
        APPEND.with(|append| *append.borrow_mut() = (fixture.ledger.paths.journal.clone(), bytes));
        fixture.ledger.compaction_threshold_bytes = 1;
        let result =
            fixture
                .ledger
                .prepare_due_compaction(1, agree_and_append, None, &RecordedAt::now())?;
        assert!(
            matches!(result, Some(JournalCompaction::Compacted { .. })),
            "append must not starve automatic compaction: {result:?}"
        );
        let replay = Journal::replay_read_only(&fixture.ledger.paths.journal)?;
        assert!(replay.reservations.is_ok());
        assert!(
            journal::complete_record_events(&fixture.journal()?)?
                .iter()
                .any(|kept| kept.event_id == event.event_id)
        );
        Ok(())
    }

    #[test]
    fn compaction_checks_an_incomplete_final_record_under_the_mutation_lock()
    -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let mut journal = fs::OpenOptions::new()
            .append(true)
            .open(&fixture.ledger.paths.journal)?;
        let original = fixture.journal()?;
        journal.set_len(u64::try_from(original.len() - 1)?)?;

        assert!(matches!(
            fixture.ledger.compact_journal(),
            Err(JournalCompactionError::Refused(
                _,
                CompactionRefusal::IncompleteFinalRecord
            ))
        ));
        assert_eq!(fixture.journal()?, &original[..original.len() - 1]);

        let mut writer = Some(MutationLock::acquire(
            &fixture.ledger.paths.lock,
            MUTATING_VERB_CONTENTION_TOLERANCE,
        )?);
        let now = RecordedAt::now();
        let (_lock, preparation) = fixture.ledger.prepare_explicit_compaction(|| {
            let preparation =
                fixture
                    .ledger
                    .prepare_compaction(fixture.repo_instance_id, replays_agree, &now, 0);
            if let Some(writer) = writer.take() {
                let path = &fixture.ledger.paths.journal;
                journal
                    .write_all(b"\n")
                    .map_err(LedgerError::io_at("finish the journal record", path))?;
                journal
                    .sync_all()
                    .map_err(LedgerError::io_at("sync the journal", path))?;
                drop(writer);
            } else {
                // The second preparation runs while other commands can take the lock.
                drop(MutationLock::acquire(
                    &fixture.ledger.paths.lock,
                    Duration::ZERO,
                )?);
            }
            preparation
        })?;
        assert!(matches!(preparation, CompactionPreparation::Ready(_)));
        Ok(())
    }

    #[test]
    fn a_wait_for_a_checkpoint_writer_releases_the_mutation_lock() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let ledger = &fixture.ledger;
        let CompactionPreparation::Ready(mut prepared) = ledger.prepare_compaction(
            fixture.repo_instance_id,
            replays_agree,
            &RecordedAt::now(),
            0,
        )?
        else {
            return Err("superseded observations must prepare a rewrite".into());
        };
        let lock = MutationLock::acquire(&ledger.paths.lock, MUTATING_VERB_CONTENTION_TOLERANCE)?;
        // A replay checkpoint writer holds the journal that it replays.
        let writer = File::open(&ledger.paths.journal)?;
        writer.lock()?;

        let mut events = journal::complete_record_events(&fixture.journal()?)?;
        let (renewal, _) = fixtures::renewal_and_observation(&events)?;
        let mut appended = events.pop().ok_or("the journal has records")?;
        appended.event_id = EventId::new();
        appended.projection_generation =
            ProjectionGeneration::from(u64::from(appended.projection_generation) + 1);
        appended.operation = renewal;
        let appended_id = appended.event_id;
        let (record, _) = fixtures::journal_bytes(&[appended])?;

        let publication = thread::scope(|scope| -> Result<_, Box<dyn Error>> {
            let compaction = scope.spawn(|| {
                ledger
                    .lock_original_journal(lock, &mut prepared)
                    .map_err(|error| error.to_string())
            });
            // Only the release of the compaction's lock makes this lock free.
            let command = MutationLock::acquire(&ledger.paths.lock, MUTATION_LOCK_RELEASE_LIMIT);
            // The compaction still waits, so the rewrite does not hold this record yet.
            let write = File::options()
                .append(true)
                .open(&ledger.paths.journal)
                .and_then(|mut journal| journal.write_all(&record));
            drop(writer);
            drop(command?);
            write?;
            Ok(compaction
                .join()
                .map_err(|_| "the compaction thread panicked")??)
        })?;
        assert!(matches!(publication, PublicationLocking::Locked(..)));
        let kept = journal::complete_record_events(&fs::read(&prepared.journal_path)?)?;
        assert_eq!(kept.last().map(|event| event.event_id), Some(appended_id));
        assert_eq!(prepared.replay.record_count, u64::try_from(kept.len())?);
        Ok(())
    }

    #[test]
    fn appends_racing_compaction_all_survive() -> Result<(), Box<dyn Error>> {
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let (renewal, observation) = fixtures::renewal_and_observation(&events[..rejected])?;
        let fixture = CompactionFixture::holding(events[..rejected].to_vec())?;
        let start = Barrier::new(2);
        let (renewals, observations) = thread::scope(|scope| -> Result<_, Box<dyn Error>> {
            let renewals = scope.spawn(|| {
                start.wait();
                (0..RACING_RENEWALS)
                    .map(|_| fixtures::append(&fixture.ledger, &renewal))
                    .collect::<Result<Vec<_>, _>>()
            });
            start.wait();
            let mut observations = Vec::new();
            for _ in 0..RACING_COMPACTIONS {
                observations.push(fixtures::append(&fixture.ledger, &observation)?);
                let compaction = fixture.ledger.compact_journal()?;
                assert!(
                    matches!(compaction, JournalCompaction::Compacted { .. }),
                    "{compaction:?}"
                );
            }
            let renewals = renewals
                .join()
                .map_err(|_| "the renewal thread panicked")??;
            Ok((renewals, observations))
        })?;
        let survivors = journal::complete_record_events(&fixture.journal()?)?
            .into_iter()
            .map(|event| event.event_id)
            .collect::<BTreeSet<_>>();

        assert!(renewals.iter().all(|event_id| survivors.contains(event_id)));
        let (superseded, latest) = observations.split_at(RACING_COMPACTIONS - 1);
        assert!(
            superseded
                .iter()
                .all(|event_id| !survivors.contains(event_id))
        );
        assert!(latest.iter().all(|event_id| survivors.contains(event_id)));
        fixture.ledger.read_validated_journal()?;
        Ok(())
    }

    #[test]
    fn lock_free_reads_never_see_cache_ahead_across_compaction() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let paths = &fixture.ledger.paths;
        let checkpoint = ReplayCheckpoint::new(&paths.replay_checkpoint, fixture.repo_instance_id);
        let original_projection = fixture.repository.path().join("original-projection.json");
        let mut replays = Vec::new();
        let mut failures = Vec::new();

        // At each boundary a reader replays the journal, and every replay taken so far reads the
        // projection, as a reader that replayed at an earlier boundary would.
        let compaction = fixture.ledger.compact_journal_observing(|boundary| {
            if boundary == PublicationBoundary::BeforeProjection
                && let Err(error) = fs::copy(&paths.projection, &original_projection)
            {
                failures.push(format!("{boundary:?}: {error}"));
            }
            match Journal::replay_read_only_from_checkpoint(&paths.journal, &checkpoint) {
                Ok(replay) => replays.push(replay),
                Err(error) => failures.push(format!("{boundary:?}: {error}")),
            }
            for replay in &replays {
                if let Err(error) =
                    projection::read_validated(&paths.projection, fixture.repo_instance_id, replay)
                {
                    failures.push(format!("{boundary:?}: {error}"));
                }
            }
        })?;

        assert!(matches!(compaction, JournalCompaction::Compacted { .. }));
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(replays.len(), 3);
        // The reverse order would pair the compacted journal with the original projection.
        assert!(matches!(
            projection::read_validated(&original_projection, fixture.repo_instance_id, &replays[2]),
            Err(ProjectionError::CacheAhead(_))
        ));
        Ok(())
    }

    #[test]
    fn compaction_leaves_a_checkpoint_for_the_new_journal() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let paths = &fixture.ledger.paths;

        assert!(matches!(
            fixture.ledger.compact_journal()?,
            JournalCompaction::Compacted { .. }
        ));
        let contents = fs::read(&paths.replay_checkpoint)?;
        let header_end = contents
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or("the checkpoint holds a header line")?;
        let header = serde_json::from_slice::<Value>(&contents[..header_end])?;
        let checkpoint = ReplayCheckpoint::new(&paths.replay_checkpoint, fixture.repo_instance_id);
        let (deferred, _) = checkpoint
            .deferred_edit_start(&paths.journal)?
            .ok_or("compaction must checkpoint the replacement journal")?;
        let checkpointed = deferred.complete().ok_or("checkpoint parts must decode")?;
        let journal = fs::metadata(&paths.journal)?;

        assert_eq!(header["journal"]["device"], journal.dev());
        assert_eq!(header["journal"]["inode"], journal.ino());
        assert_eq!(header["end_offset"], journal.len());
        assert_eq!(checkpointed, Journal::replay_read_only(&paths.journal)?);
        Ok(())
    }

    #[test]
    fn checkpoint_writers_cannot_use_the_original_journal_during_compaction()
    -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let original = fs::File::open(&fixture.ledger.paths.journal)?;
        let mut observed = Vec::new();
        let result = fixture.ledger.compact_journal_observing(|boundary| {
            observed.push(boundary);
            assert!(
                matches!(original.try_lock(), Err(fs::TryLockError::WouldBlock)),
                "the original journal must exclude checkpoint writers at {boundary:?}"
            );
        })?;
        assert!(matches!(result, JournalCompaction::Compacted { .. }));
        assert_eq!(observed.len(), 3);
        original.try_lock()?;
        Ok(())
    }

    #[test]
    fn a_pre_compaction_checkpoint_is_ignored() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let paths = &fixture.ledger.paths;
        let checkpoint = ReplayCheckpoint::new(&paths.replay_checkpoint, fixture.repo_instance_id);
        checkpoint.store_for_journal_file(
            &Journal::replay_read_only(&paths.journal)?,
            &fs::metadata(&paths.journal)?,
            &fixture.journal()?,
        )?;
        let pre_compaction = fs::read(&paths.replay_checkpoint)?;

        assert!(matches!(
            fixture.ledger.compact_journal()?,
            JournalCompaction::Compacted { .. }
        ));
        // A lock-free reader of the original journal stores its checkpoint after compaction
        // stores the new journal's.
        fs::write(&paths.replay_checkpoint, pre_compaction)?;

        assert_eq!(
            Journal::replay_read_only_from_checkpoint(&paths.journal, &checkpoint)?,
            Journal::replay_read_only(&paths.journal)?
        );
        Ok(())
    }

    #[test]
    fn a_transaction_compacts_the_journal_once_superseded_records_reach_the_threshold()
    -> Result<(), Box<dyn Error>> {
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let (renewal, observation) = fixtures::renewal_and_observation(&events[..rejected])?;
        let mut fixture = CompactionFixture::holding(events[..rejected].to_vec())?;
        let droppable = fixtures::superseded_bytes(&fixture.ledger)?;
        fixture.ledger.compaction_threshold_bytes = droppable + 1;
        let inode = fs::metadata(&fixture.ledger.paths.journal)?.ino();

        let renewed = fixtures::append(&fixture.ledger, &renewal)?;
        assert_eq!(fs::metadata(&fixture.ledger.paths.journal)?.ino(), inode);
        assert_eq!(fixtures::superseded_bytes(&fixture.ledger)?, droppable);

        let observed = fixtures::append(&fixture.ledger, &observation)?;
        let survivors = journal::complete_record_events(&fixture.journal()?)?
            .into_iter()
            .map(|event| event.event_id)
            .collect::<BTreeSet<_>>();
        assert_ne!(fs::metadata(&fixture.ledger.paths.journal)?.ino(), inode);
        assert_eq!(fixtures::superseded_bytes(&fixture.ledger)?, 0);
        assert!(survivors.contains(&renewed) && survivors.contains(&observed));
        fixture.ledger.read_validated_journal()?;
        Ok(())
    }

    #[test]
    fn a_ref_hook_defers_due_compaction_to_the_next_ordinary_mutation() -> Result<(), Box<dyn Error>>
    {
        assert_defers_due_compaction(Ledger::open_without_compaction)
    }

    #[test]
    fn a_drift_call_defers_due_compaction_to_the_next_ordinary_mutation()
    -> Result<(), Box<dyn Error>> {
        assert_defers_due_compaction(Ledger::open_for_drift)
    }

    /// The deferring ledger keeps the journal file, and the next ordinary mutation compacts it.
    fn assert_defers_due_compaction(
        open_deferring: fn(&WorktreeContext) -> Result<Ledger, LedgerError>,
    ) -> Result<(), Box<dyn Error>> {
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let (renewal, observation) = fixtures::renewal_and_observation(&events[..rejected])?;
        let mut fixture = CompactionFixture::holding(events[..rejected].to_vec())?;
        let threshold = fixtures::superseded_bytes(&fixture.ledger)? + 1;
        fixture.ledger.compaction_threshold_bytes = threshold;
        let context = WorktreeContext::discover(fixture.repository.path())?;
        let mut deferring = open_deferring(&context)?;
        deferring.compaction_threshold_bytes = threshold;
        let original = fixture.journal()?;
        let inode = fs::metadata(&deferring.paths.journal)?.ino();

        let outcome = deferring.transact_reconciliation(
            WorktreeId::new(),
            CoordinationRunId::new(),
            |_| ReconciliationValidation::<(), ()>::Apply {
                operations:             vec![observation.clone()],
                cover_actors:           std::collections::HashMap::new(),
                unrecorded_commits:     Vec::new(),
                recoverable_operations: Vec::new(),
                action:                 (),
            },
            |(), _, _| Ok::<(), std::io::Error>(()),
        )?;
        assert!(matches!(
            outcome,
            LedgerReconciliationOutcome::Appended { .. }
        ));
        let appended = fixture.journal()?;
        assert!(appended.starts_with(&original) && appended.len() > original.len());
        assert_eq!(fs::metadata(&deferring.paths.journal)?.ino(), inode);
        assert!(fixtures::superseded_bytes(&deferring)? >= threshold);

        let renewed = fixtures::append(&fixture.ledger, &renewal)?;
        assert_ne!(fs::metadata(&deferring.paths.journal)?.ino(), inode);
        assert_eq!(fixtures::superseded_bytes(&fixture.ledger)?, 0);
        assert!(
            journal::complete_record_events(&fixture.journal()?)?
                .iter()
                .any(|event| event.event_id == renewed)
        );
        fixture.ledger.read_validated_journal()?;
        Ok(())
    }

    /// The compaction plan for `journal`, with no smallest number of freed bytes.
    fn plan_of(
        mut journal: &[u8],
        repository: RepoInstanceId,
        now: &RecordedAt,
    ) -> Result<CompactionPlanning, JournalCompactionError> {
        CompactionPlan::of(
            &mut journal,
            repository,
            now,
            Path::new(""),
            Path::new("/ledger/journal.ndjson"),
            0,
        )
    }

    impl PlannedRecords {
        /// What the compaction plan for `journal` does with its records.
        pub(in crate::ledger::compaction) fn of_journal(
            journal: &[u8],
            repository: RepoInstanceId,
            now: &RecordedAt,
        ) -> Result<Self, JournalCompactionError> {
            Ok(match plan_of(journal, repository, now)? {
                CompactionPlanning::Rewrite(plan) => plan.planned_records,
                CompactionPlanning::Unchanged(planned_records) => planned_records,
            })
        }
    }

    /// The compacted journal that `plan` makes from `journal`.
    fn kept_bytes(plan: &CompactionPlan, mut journal: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
        let path = Path::new("/ledger/journal.ndjson");
        let mut kept = Vec::new();
        let last_record =
            write_kept_records(&plan.retentions, &mut journal, path, &mut kept, path)?;
        assert_eq!(
            kept.split_inclusive(|byte| *byte == b'\n').next_back(),
            Some(last_record.as_slice())
        );
        Ok(kept)
    }

    /// A journal whose first records a compaction removes.
    struct HistoryJournal {
        /// What the journal shows.
        case:            &'static str,
        events:          Vec<JournalEvent>,
        /// How many records the compaction removes from the start.
        removed_records: usize,
    }

    /// A last selection of an ended session, and the same journal with each record that ends it.
    fn selection_journals(records: &HistoryRecords) -> Result<[HistoryJournal; 3], Box<dyn Error>> {
        let [released, live] = [(); 2].map(|()| ReservationId::new());
        let mut events = records.finished(ReservationId::new())?;
        let unneeded_records = events.len();
        events.extend([
            records.claim(released),
            records.record(&fixtures::selection("ended-session", released))?,
            records.release(released)?,
        ]);
        let expired_records = events.len();
        events.push(records.claim(live));
        events.push(records.record(&fixtures::selection("other-session", live))?);
        let mut selected = events.clone();
        selected.push(records.record(&fixtures::selection("ended-session", live))?);
        let mut cleared = events.clone();
        cleared.push(records.record(&fixtures::selection_clear("ended-session"))?);
        Ok([
            HistoryJournal {
                case: "the last selection of a session keeps its reservation",
                events,
                removed_records: unneeded_records,
            },
            HistoryJournal {
                case:            "a later selection ends the selection",
                events:          selected,
                removed_records: expired_records,
            },
            HistoryJournal {
                case:            "a clear ends the selection",
                events:          cleared,
                removed_records: expired_records,
            },
        ])
    }

    fn no_reservation_journal(records: &HistoryRecords) -> Result<HistoryJournal, Box<dyn Error>> {
        let mut events = records.finished(ReservationId::new())?;
        let removed_records = events.len();
        events.push(records.record(&fixtures::selection_clear("ended-session"))?);
        events.push(records.claim(ReservationId::new()));
        Ok(HistoryJournal {
            case: "a record that names no reservation stays",
            events,
            removed_records,
        })
    }

    /// An expired reservation that the last record names, and the same journal with a later claim.
    fn last_record_journals(
        records: &HistoryRecords,
    ) -> Result<[HistoryJournal; 2], Box<dyn Error>> {
        let unneeded = records.finished(ReservationId::new())?;
        let last = records.finished(ReservationId::new())?;
        let events = [unneeded.as_slice(), &last].concat();
        let finished_records = events.len();
        let mut with_live_claim = events.clone();
        with_live_claim.push(records.claim(ReservationId::new()));
        Ok([
            HistoryJournal {
                case: "the last record keeps its reservation",
                events,
                removed_records: unneeded.len(),
            },
            HistoryJournal {
                case:            "an earlier record keeps no reservation",
                events:          with_live_claim,
                removed_records: finished_records,
            },
        ])
    }

    /// Two connected reservations that no root reaches, and the same journal with a record that
    /// connects them to a live claim.
    fn chain_journals(records: &HistoryRecords) -> Result<[HistoryJournal; 2], Box<dyn Error>> {
        let [live, between, end] = [(); 3].map(|()| ReservationId::new());
        let mut events = records.finished(ReservationId::new())?;
        let unneeded_records = events.len();
        events.extend(records.finished(between)?);
        events.extend(records.finished(end)?);
        events.push(records.record(&fixtures::refusal(&[between, end]))?);
        let expired_records = events.len();
        events.push(records.claim(live));
        let mut connected = events.clone();
        connected.push(records.record(&fixtures::refusal(&[live, between]))?);
        // This last record names only the live reservation. Without it, the refusal is the last
        // record and makes `between` a root.
        connected.push(records.record(&fixtures::renewal(live))?);
        Ok([
            HistoryJournal {
                case: "no root reaches the chain",
                events,
                removed_records: expired_records,
            },
            HistoryJournal {
                case:            "the live claim keeps the complete chain",
                events:          connected,
                removed_records: unneeded_records,
            },
        ])
    }

    /// An observation that names `live` and the finished `old`, and then one observation for each
    /// reservation in `observed_later`. The last record names only `live`.
    fn observation_journal(
        records: &HistoryRecords,
        live: ReservationId,
        old: ReservationId,
        observed_later: &[ReservationId],
    ) -> Result<Vec<JournalEvent>, Box<dyn Error>> {
        let observation = |ids: &[ReservationId]| {
            records.record(&serde_json::to_value(fixtures::holder_extent(ids)?)?)
        };
        let mut events = records.finished(old)?;
        events.push(records.claim(live));
        events.push(observation(&[live, old])?);
        for id in observed_later {
            events.push(observation(&[*id])?);
        }
        events.push(records.record(&fixtures::renewal(live))?);
        Ok(events)
    }

    /// How many records a compaction removes from the start of the journal. The compacted journal
    /// must hold every later record, byte for byte, and its replay must agree with the plan.
    fn removed_records(
        records: &HistoryRecords,
        events: Vec<JournalEvent>,
    ) -> Result<usize, Box<dyn Error>> {
        let (repository, journal, record_ends) = fixtures::repository_journal(events)?;
        let now = records.later_by(PLAN_DELAY);
        let kept = match plan_of(&journal, repository, &now)? {
            CompactionPlanning::Rewrite(plan) => {
                let kept = kept_bytes(&plan, &journal)?;
                let (compacted, _) = JournalReplay::empty().extended_over(&kept)?;
                assert!(
                    replays_agree(&plan.replay, &compacted),
                    "the compacted journal replays as the plan expects"
                );
                kept
            },
            CompactionPlanning::Unchanged(_) => journal.clone(),
        };
        assert!(
            journal.ends_with(&kept),
            "the compaction removes only records at the start"
        );
        let removed_bytes = journal.len() - kept.len();
        Ok(record_ends
            .iter()
            .position(|record_end| *record_end == removed_bytes)
            .ok_or("the compaction removes complete records")?)
    }

    /// An `answer` operation that permits work beside `holder` on `scopes`.
    fn answer_naming(holder: ReservationId, scopes: &Value) -> Value {
        serde_json::json!({
            "op": "answer", "scopes": scopes,
            "authorizations": [{
                "kind": "override", "blocker": holder, "reason": "allow parallel work",
                "overlaps": [{
                    "reservation_id": holder, "scope_revision": "a".repeat(64),
                    "scopes": scopes,
                }],
            }],
        })
    }

    /// The fixed sets of one of the [`sequence_journals`].
    struct Sequence {
        name:               String,
        /// The names of the claims, in their order. A plan of the sequence alone keeps all of
        /// them.
        claims:             &'static [&'static str],
        /// The names of the claims that a plan keeps when the sequence comes after history.
        kept_after_history: &'static [&'static str],
    }

    /// The fixed sets of the [`sequence_journals`], in their order.
    fn sequences() -> Vec<Sequence> {
        [
            Sequence {
                name:               "fold".to_owned(),
                claims:             FOLD_CLAIMS,
                kept_after_history: FOLD_CLAIMS,
            },
            Sequence {
                name:               "round trip".to_owned(),
                claims:             ROUND_TRIP_CLAIMS,
                kept_after_history: ROUND_TRIP_CLAIMS,
            },
        ]
        .into_iter()
        .chain(GENERATED_SEEDS.map(|seed| Sequence {
            name:               format!("seed {seed}"),
            claims:             ROUND_TRIP_CLAIMS,
            kept_after_history: if seed == SEED_WITHOUT_FIRST_HISTORY {
                &ROUND_TRIP_AND_HISTORY[1..]
            } else {
                ROUND_TRIP_AND_HISTORY
            },
        }))
        .collect()
    }

    /// The accepted fold sequence, the accepted round-trip sequence, and one
    /// [`generated_journal`] of the round-trip sequence for each of [`GENERATED_SEEDS`]. Each
    /// sequence comes after `history`.
    fn sequence_journals(
        history: &[JournalEvent],
    ) -> Result<Vec<Vec<JournalEvent>>, Box<dyn Error>> {
        let fold = journal::fold_sequence_events()?;
        let (round_trip, rejected) = fixtures::recent_round_trip_events()?;
        let base = [history, &round_trip[..rejected]].concat();
        let mut journals = vec![[history, accepted_prefix(&fold)].concat(), base.clone()];
        for seed in GENERATED_SEEDS {
            journals.push(generated_journal(&base, seed)?);
        }
        Ok(journals)
    }

    /// The longest prefix of `events` that reservation replay accepts.
    fn accepted_prefix(events: &[JournalEvent]) -> &[JournalEvent] {
        let accepted = (0..=events.len())
            .rev()
            .find(|length| RetainedReservationSet::replay(&events[..*length]).is_ok())
            .unwrap_or(0);
        &events[..accepted]
    }

    /// The reservations that `events` claim, in the order of the claims.
    fn claimed_reservations(events: &[JournalEvent]) -> Vec<ReservationId> {
        events
            .iter()
            .filter_map(|event| match &event.operation {
                JournalOperation::Claim { reservation_id, .. } => Some(*reservation_id),
                _ => None,
            })
            .collect()
    }

    /// `base` with up to [`GENERATED_OBSERVATIONS`] merge extent observations inserted, each at a
    /// position `seed` selects, naming one or two claimed reservations in either record form, and
    /// kept only where reservation replay accepts it.
    fn generated_journal(
        base: &[JournalEvent],
        seed: u64,
    ) -> Result<Vec<JournalEvent>, Box<dyn Error>> {
        let claimed = claimed_reservations(base);
        let mut random = Xorshift(seed);
        let mut events = base.to_vec();
        for _ in 0..GENERATED_OBSERVATIONS {
            let first = claimed[random.below(claimed.len())?];
            let second = claimed[random.below(claimed.len())?];
            let operation = match (first == second, random.below(2)? == 0) {
                (true, true) => fixtures::legacy_extent(first)?,
                (true, false) => fixtures::holder_extent(&[first])?,
                (false, _) => fixtures::holder_extent(&[first, second])?,
            };
            let mut event = events[0].clone();
            event.event_id = EventId::new();
            event.operation = operation;
            let position = 1 + random.below(events.len())?;
            events.insert(position, event);
            if RetainedReservationSet::replay(&events).is_err() {
                events.remove(position);
            }
        }
        if events.len() == base.len() {
            return Err(format!("seed {seed} inserted no observation").into());
        }
        fixtures::number_generations(&mut events);
        Ok(events)
    }

    /// A xorshift generator, so each seed selects the same journal on every run.
    struct Xorshift(u64);

    impl Xorshift {
        /// The next value below `bound`.
        fn below(&mut self, bound: usize) -> Result<usize, TryFromIntError> {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % u64::try_from(bound)?)
        }
    }

    /// Whether every line of `kept` appears, byte for byte and in order, among the lines of
    /// `journal`.
    fn is_line_subsequence(kept: &[u8], journal: &[u8]) -> bool {
        let mut lines = journal.split_inclusive(|byte| *byte == b'\n');
        kept.split_inclusive(|byte| *byte == b'\n')
            .all(|kept_line| lines.any(|line| line == kept_line))
    }
}
