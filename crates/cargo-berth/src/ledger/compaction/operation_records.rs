//! How many journal records of each operation a compaction removes and keeps, and the file that
//! stores these counts with the rules that keep the records.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs;
use std::fs::File;
use std::fs::Metadata;
use std::io;
use std::mem::Discriminant;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;

use super::journal_compaction::JournalRecords;
use super::kept_history::KeptHistory;
use crate::ids::RecordedAt;
use crate::ledger::constants::JOURNAL_OPERATIONS_FILE_NAME;
use crate::ledger::handle::Ledger;
use crate::ledger::history::RecordFacts;
use crate::ledger::history::RecordRetention;
use crate::ledger::journal::JournalFileIdentity;
use crate::ledger::journal::JournalOperation;
use crate::ledger::publication;

/// What a compaction plan does with the journal.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PlannedRewrite {
    /// The plan frees enough bytes, so the compaction starts the rewrite.
    Started,
    /// The plan frees too few bytes, so the journal stays as it is. The removed counts of the
    /// operations show what a rewrite can remove.
    TooFewBytes,
}

/// What a compaction plan does with the journal records, and why it keeps some.
pub(super) struct PlannedRecords {
    /// The records of each operation, the operation with the most bytes first.
    pub(super) operations:   Vec<OperationRecords>,
    /// Which rules keep the kept records.
    pub(super) kept_history: KeptHistory,
}

/// The file in which a person can read the counts of the last compaction plan.
#[derive(Serialize)]
struct OperationReport<'plan> {
    /// The time that the plan uses to find expired history.
    planned_at:      &'plan RecordedAt,
    #[serde(rename = "rewrite")]
    planned_rewrite: PlannedRewrite,
    operations:      &'plan [OperationRecords],
    kept_history:    &'plan KeptHistory,
}

/// The `op` field of a journal record.
#[derive(Deserialize)]
struct OperationTag {
    op: String,
}

/// The journal records of one operation that a compaction removes and keeps.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct OperationRecords {
    /// The `op` value that these records have in the journal.
    pub(crate) operation: String,
    /// The records that the compaction removes.
    pub(crate) removed:   JournalRecords,
    /// The records that the compaction keeps.
    pub(crate) remaining: JournalRecords,
}

impl OperationRecords {
    const fn named(operation: String) -> Self {
        Self {
            operation,
            removed: JournalRecords::NONE,
            remaining: JournalRecords::NONE,
        }
    }

    const fn bytes(&self) -> u64 { self.removed.bytes + self.remaining.bytes }
}

/// The name of each operation that a journal holds.
#[derive(Default)]
pub(super) struct OperationNames(HashMap<Discriminant<JournalOperation>, String>);

impl OperationNames {
    /// Keep the name of `operation`. Only the first record of each operation is encoded.
    pub(super) fn observe(&mut self, operation: &JournalOperation) -> Result<(), Error> {
        if let Entry::Vacant(entry) = self.0.entry(std::mem::discriminant(operation)) {
            entry.insert(operation_name(operation)?);
        }
        Ok(())
    }

    /// Count `records` for each operation. `retentions` says what the plan does with each record.
    /// The operation with the most bytes is first.
    pub(super) fn count(
        self,
        records: &[RecordFacts],
        retentions: &[RecordRetention],
    ) -> Vec<OperationRecords> {
        let mut operations = self
            .0
            .into_iter()
            .map(|(kind, name)| (kind, OperationRecords::named(name)))
            .collect::<HashMap<_, _>>();
        for (record, retention) in records.iter().zip(retentions) {
            if let Some(operation) = operations.get_mut(&record.operation()) {
                match retention {
                    RecordRetention::Keep => operation.remaining.add(record.bytes()),
                    RecordRetention::Remove => operation.removed.add(record.bytes()),
                }
            }
        }
        let mut operations = operations.into_values().collect::<Vec<_>>();
        sort_by_bytes(&mut operations);
        operations
    }
}

impl Ledger {
    /// Store the counts of a compaction plan for a person to read. No command reads the file. A
    /// failed write keeps the earlier file and changes no compaction.
    ///
    /// `journal` is the file that the plan read. If another file replaced it, the counts do not
    /// describe the current journal, so this call stores nothing.
    pub(super) fn record_operations(
        &self,
        journal: &Metadata,
        planned_at: &RecordedAt,
        planned_rewrite: PlannedRewrite,
        planned_records: &PlannedRecords,
    ) {
        let Ok(_operations_lock) = self.lock_operations() else {
            return;
        };
        if !fs::metadata(&self.paths.journal).is_ok_and(|current| {
            JournalFileIdentity::from(&current) == JournalFileIdentity::from(journal)
        }) {
            return;
        }
        publication::publish_record(
            &self.operations_path(),
            &OperationReport {
                planned_at,
                planned_rewrite,
                operations: &planned_records.operations,
                kept_history: &planned_records.kept_history,
            },
        );
    }

    /// Lock the counts until the returned file closes.
    ///
    /// [`Self::record_operations`] compares the journal file and stores the counts in one lock.
    /// Reinitialization removes the counts and replaces the journal in one lock. Thus no counts of
    /// a discarded journal stay. If only the lock call of the reinitialization fails, it continues
    /// without the lock, and an old compaction can still store its counts. The lock is on the
    /// repository identity file, because no command replaces that file and no other step locks it.
    pub(in crate::ledger) fn lock_operations(&self) -> io::Result<File> {
        let file = File::open(&self.paths.repo_instance_id)?;
        file.lock()?;
        Ok(file)
    }

    /// Remove the counts of a journal that reinitialization discards.
    pub(in crate::ledger) fn remove_operations(&self) {
        std::mem::drop(fs::remove_file(self.operations_path()));
    }

    fn operations_path(&self) -> PathBuf { self.paths.directory.join(JOURNAL_OPERATIONS_FILE_NAME) }
}

/// Add records that the compacted journal keeps. Each one has its operation name and byte length.
pub(super) fn add_kept_records(
    operations: &mut Vec<OperationRecords>,
    kept: impl IntoIterator<Item = (String, u64)>,
) {
    for (name, bytes) in kept {
        if let Some(operation) = operations
            .iter_mut()
            .find(|operation| operation.operation == name)
        {
            operation.remaining.add(bytes);
        } else {
            let mut operation = OperationRecords::named(name);
            operation.remaining.add(bytes);
            operations.push(operation);
        }
    }
    sort_by_bytes(operations);
}

/// The `op` value that a journal record of `operation` has.
pub(super) fn operation_name(operation: &JournalOperation) -> Result<String, Error> {
    OperationTag::deserialize(serde_json::to_value(operation)?).map(|tag| tag.op)
}

fn sort_by_bytes(operations: &mut [OperationRecords]) {
    operations.sort_by(|left, right| {
        (Reverse(left.bytes()), &left.operation).cmp(&(Reverse(right.bytes()), &right.operation))
    });
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::fs::File;
    use std::fs::OpenOptions;
    use std::fs::TryLockError;
    use std::io;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;
    use std::process::Command;
    use std::sync::OnceLock;
    use std::thread;

    use cargo_berth_test_support::CommandDeadlineExt as _;
    use serde_json::Value;

    use super::OperationRecords;
    use super::PlannedRecords;
    use super::PlannedRewrite;
    use crate::ids::RecordedAt;
    use crate::ledger::compaction::fixtures;
    use crate::ledger::compaction::fixtures::CompactionFixture;
    use crate::ledger::compaction::journal_compaction;
    use crate::ledger::compaction::journal_compaction::CompactionPreparation;
    use crate::ledger::compaction::journal_compaction::JournalCompaction;
    use crate::ledger::compaction::journal_compaction::JournalRecords;
    use crate::ledger::compaction::kept_history::KeptHistory;
    use crate::ledger::constants::JOURNAL_OPERATIONS_FILE_NAME;
    use crate::ledger::handle::Ledger;
    #[cfg(target_os = "linux")]
    use crate::ledger::journal::JournalFileIdentity;

    #[test]
    fn a_compaction_counts_each_operation() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let JournalCompaction::Compacted {
            removed,
            remaining,
            operations,
        } = fixture.ledger.compact_journal()?
        else {
            return Err("the round-trip sequence supersedes two observations".into());
        };

        assert_eq!(total(&operations, |operation| operation.removed), removed);
        assert_eq!(
            total(&operations, |operation| operation.remaining),
            remaining
        );
        let removed_operations = operations
            .iter()
            .filter(|operation| operation.removed.records > 0)
            .map(|operation| operation.operation.as_str())
            .collect::<Vec<_>>();
        assert_eq!(removed.records, 2);
        assert!(
            removed_operations
                .iter()
                .all(|name| name.ends_with("merge_extent_observed")),
            "{removed_operations:?}"
        );
        assert!(
            operations.is_sorted_by_key(|operation| std::cmp::Reverse(operation.bytes())),
            "the operation with the most bytes is first"
        );
        let report = report(&fixture)?;
        assert_eq!(report["rewrite"], "started");
        assert_eq!(report["operations"], serde_json::to_value(&operations)?);
        assert!(report["kept_history"]["causes"].is_object());
        Ok(())
    }

    /// The report is there before the publication, so an attempt that publishes nothing has it too.
    #[test]
    fn a_record_appended_after_the_plan_is_a_kept_record() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let CompactionPreparation::Ready(mut prepared) = fixture.ledger.prepare_compaction(
            fixture.repo_instance_id,
            journal_compaction::replays_agree,
            &RecordedAt::now(),
            0,
        )?
        else {
            return Err("the round-trip sequence supersedes two observations".into());
        };
        assert_eq!(report(&fixture)?["rewrite"], "started");
        let (events, rejected) = fixtures::recent_round_trip_events()?;
        let (renewal, observation) = fixtures::renewal_and_observation(&events[..rejected])?;
        fixtures::append(&fixture.ledger, &renewal)?;
        fixtures::append(&fixture.ledger, &observation)?;

        let before = kept(&prepared.result, "renew")?;
        assert!(prepared.include_committed_tail(&fixture.ledger.paths.journal)?);
        assert_eq!(kept(&prepared.result, "renew")?, before + 1);
        let JournalCompaction::Compacted {
            remaining,
            operations,
            ..
        } = &prepared.result
        else {
            return Err("the plan removes records".into());
        };
        assert_eq!(
            total(operations, |operation| operation.remaining),
            *remaining
        );
        Ok(())
    }

    #[test]
    fn a_plan_that_frees_too_few_bytes_stores_its_counts() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let journal = fixture.journal()?;
        let CompactionPreparation::Unchanged(_) = fixture.ledger.prepare_compaction(
            fixture.repo_instance_id,
            journal_compaction::replays_agree,
            &RecordedAt::now(),
            u64::MAX,
        )?
        else {
            return Err("no plan frees that many bytes".into());
        };

        let report = report(&fixture)?;
        assert_eq!(report["rewrite"], "too_few_bytes");
        let bytes = report["operations"]
            .as_array()
            .ok_or("the report lists the operations")?
            .iter()
            .flat_map(|operation| {
                ["removed", "remaining"].map(|part| operation[part]["bytes"].as_u64())
            })
            .sum::<Option<u64>>();
        assert_eq!(bytes, Some(u64::try_from(journal.len())?));
        assert!(report["kept_history"]["causes"].is_object());
        assert_eq!(fixture.journal()?, journal);
        Ok(())
    }

    /// A compaction can read the journal before a reinitialization and store its counts after it.
    #[test]
    fn a_plan_of_a_replaced_journal_stores_no_counts() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let discarded = fs::metadata(&fixture.ledger.paths.journal)?;
        Ledger::reinitialize_after_review(fixture.repository.path())?;
        let record = |journal| {
            fixture.ledger.record_operations(
                journal,
                &RecordedAt::now(),
                PlannedRewrite::TooFewBytes,
                &no_records(),
            );
        };

        record(&discarded);
        assert!(!fixture.ledger.operations_path().exists());

        record(&fs::metadata(&fixture.ledger.paths.journal)?);
        assert!(fixture.ledger.operations_path().exists());
        Ok(())
    }

    /// A FIFO in place of the journal stops the compaction in its open of the journal, so the test
    /// replaces the journal before the compaction reads a record.
    #[test]
    fn a_compaction_stores_no_counts_of_a_journal_replaced_during_its_read()
    -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let records = fixture.journal()?;
        // One record always fits in the buffer of the FIFO, so its write does not wait.
        let first_record = records
            .split_inclusive(|byte| *byte == b'\n')
            .next()
            .ok_or("the journal has records")?;
        let journal = &fixture.ledger.paths.journal;
        let replacement = fixture.ledger.paths.directory.join("journal.replacement");
        fs::rename(journal, &replacement)?;
        make_fifo(journal)?;

        let reader = OnceLock::new();
        let is_planned = thread::scope(|scope| {
            let compaction = scope.spawn(|| {
                let _reader = ReaderAfterWork {
                    path:   journal,
                    reader: &reader,
                };
                matches!(
                    fixture.ledger.prepare_compaction(
                        fixture.repo_instance_id,
                        journal_compaction::replays_agree,
                        &RecordedAt::now(),
                        u64::MAX,
                    ),
                    Ok(CompactionPreparation::Unchanged(_))
                )
            });
            // This open returns when the compaction opens the FIFO or ends.
            let mut writer = OpenOptions::new().write(true).open(journal)?;
            fs::rename(&replacement, journal)?;
            writer.write_all(first_record)?;
            drop(writer);
            compaction
                .join()
                .map_err(|_| io::Error::other("the compaction panicked"))
        })?;

        assert!(is_planned);
        assert!(!fixture.ledger.operations_path().exists());
        Ok(())
    }

    #[test]
    fn the_operations_lock_excludes_a_second_lock() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let ledger = &fixture.ledger;
        let other = File::open(&ledger.paths.repo_instance_id)?;

        let lock = ledger.lock_operations()?;
        assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));
        drop(lock);
        other.try_lock()?;
        Ok(())
    }

    /// Only Linux can lock a FIFO, which [`while_operations_lock_is_held`] needs.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_counts_and_the_replacement_of_the_journal_share_one_lock() -> Result<(), Box<dyn Error>>
    {
        let fixture = CompactionFixture::round_trip()?;
        let ledger = &fixture.ledger;
        let journal = &ledger.paths.journal;
        let operations = ledger.operations_path();
        let planned = fs::metadata(journal)?;
        let replacement = ledger.paths.directory.join("journal.replacement");
        fs::write(&replacement, b"")?;

        // The comparison is in the lock, so it finds a journal that was replaced before the lock.
        while_operations_lock_is_held(
            ledger,
            || {
                ledger.record_operations(
                    &planned,
                    &RecordedAt::now(),
                    PlannedRewrite::TooFewBytes,
                    &no_records(),
                );
            },
            || fs::rename(&replacement, journal),
        )?;
        assert!(!operations.exists());

        // Neither the removal of the counts nor the replacement of the journal starts before the
        // lock. This does not prove where the lock ends.
        fs::write(&operations, b"{}")?;
        let current = JournalFileIdentity::from(&fs::metadata(journal)?);
        let discarded = while_operations_lock_is_held(
            ledger,
            || ledger.discard_journal(),
            || {
                assert!(operations.exists());
                assert_eq!(JournalFileIdentity::from(&fs::metadata(journal)?), current);
                Ok(())
            },
        )?;
        discarded?;
        assert!(!operations.exists());
        assert_ne!(JournalFileIdentity::from(&fs::metadata(journal)?), current);
        Ok(())
    }

    #[test]
    fn a_failed_write_of_the_counts_changes_no_compaction() -> Result<(), Box<dyn Error>> {
        let fixture = CompactionFixture::round_trip()?;
        let path = fixture.ledger.operations_path();
        // A file cannot replace a directory.
        fs::create_dir(&path)?;
        let JournalCompaction::Compacted { removed, .. } = fixture.ledger.compact_journal()? else {
            return Err("the round-trip sequence supersedes two observations".into());
        };

        assert_eq!(removed.records, 2);
        assert!(path.is_dir());
        let left_files = fs::read_dir(&fixture.ledger.paths.directory)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|name| name.starts_with(JOURNAL_OPERATIONS_FILE_NAME))
            .collect::<Vec<_>>();
        assert_eq!(left_files, [JOURNAL_OPERATIONS_FILE_NAME]);
        Ok(())
    }

    /// Start `operation` while the test holds the lock of [`Ledger::lock_operations`]. When the
    /// operation opens the lock file, run `check`, and then release the lock.
    ///
    /// A FIFO replaces the lock file. An open for a write waits until another thread opens the FIFO
    /// for a read, so the test needs no time limit to know that the operation is at the lock.
    #[cfg(target_os = "linux")]
    fn while_operations_lock_is_held<Output: Send>(
        ledger: &Ledger,
        operation: impl FnOnce() -> Output + Send,
        check: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Output> {
        let path = &ledger.paths.repo_instance_id;
        fs::remove_file(path)?;
        make_fifo(path)?;
        let open_writer = || OpenOptions::new().write(true).open(path);
        // The first writer needs a reader. After it, no reader stays open.
        let first_reader = open_reader(path)?;
        let lock: File = open_writer()?;
        drop(first_reader);
        lock.lock()?;
        let reader = OnceLock::new();
        thread::scope(|scope| {
            let operation = scope.spawn(|| {
                // An operation without the lock ends first. This reader then lets the test
                // continue, and `check` or a later assertion fails.
                let _reader = ReaderAfterWork {
                    path,
                    reader: &reader,
                };
                operation()
            });
            let writer = open_writer()?;
            check()?;
            drop(lock);
            let output = operation
                .join()
                .map_err(|_| io::Error::other("the operation panicked"))?;
            drop(writer);
            Ok(output)
        })
    }

    /// Opens `path` for a read when the work of a thread ends, also after a panic.
    ///
    /// An open of a FIFO for a write waits for a reader. Without this one, work that ends before
    /// its own open would let the test wait without end. `reader` keeps the file open.
    struct ReaderAfterWork<'test> {
        path:   &'test Path,
        reader: &'test OnceLock<io::Result<File>>,
    }

    impl Drop for ReaderAfterWork<'_> {
        fn drop(&mut self) { std::mem::drop(self.reader.set(open_reader(self.path))); }
    }

    /// Open `path` for a read without a wait for a writer.
    fn open_reader(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    }

    /// The counts of a plan for an empty journal.
    fn no_records() -> PlannedRecords {
        PlannedRecords {
            operations:   Vec::new(),
            kept_history: KeptHistory::empty(),
        }
    }

    fn make_fifo(path: &Path) -> io::Result<()> {
        let output = Command::new("mkfifo").arg(path).bounded_output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("mkfifo failed: {output:?}")))
        }
    }

    fn total(
        operations: &[OperationRecords],
        part: impl Fn(&OperationRecords) -> JournalRecords,
    ) -> JournalRecords {
        let parts = operations.iter().map(part).collect::<Vec<_>>();
        JournalRecords {
            records: parts.iter().map(|part| part.records).sum(),
            bytes:   parts.iter().map(|part| part.bytes).sum(),
        }
    }

    /// The number of kept records of the operation `name`.
    fn kept(compaction: &JournalCompaction, name: &str) -> Result<u64, String> {
        let JournalCompaction::Compacted { operations, .. } = compaction else {
            return Err("the plan removes records".to_owned());
        };
        Ok(operations
            .iter()
            .filter(|operation| operation.operation == name)
            .map(|operation| operation.remaining.records)
            .sum())
    }

    fn report(fixture: &CompactionFixture) -> Result<Value, Box<dyn Error>> {
        let path = fixture.ledger.operations_path();
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }
}
