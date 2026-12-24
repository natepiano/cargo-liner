//! How many journal records of each operation a compaction removes and keeps.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs;
use std::mem::Discriminant;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;

use super::journal_compaction::JournalRecords;
use crate::ids::RecordedAt;
use crate::ledger::constants::JOURNAL_OPERATIONS_FILE_NAME;
use crate::ledger::handle::Ledger;
use crate::ledger::history::RecordFacts;
use crate::ledger::history::RecordRetention;
use crate::ledger::journal::JournalOperation;
use crate::ledger::publication;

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

/// The file in which a person can read the counts of the last compaction plan.
#[derive(Serialize)]
struct OperationReport<'plan> {
    /// The time that the plan uses to find expired history.
    planned_at: &'plan RecordedAt,
    rewrite:    PlannedRewrite,
    operations: &'plan [OperationRecords],
}

/// The `op` field of a journal record.
#[derive(Deserialize)]
struct OperationTag {
    op: String,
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

impl Ledger {
    /// Store the counts of a compaction plan for a person to read. No command reads the file. A
    /// failed write keeps the earlier file and changes no compaction.
    pub(super) fn record_operations(
        &self,
        planned_at: &RecordedAt,
        rewrite: PlannedRewrite,
        operations: &[OperationRecords],
    ) {
        publication::publish_record(
            &self.operations_path(),
            &OperationReport {
                planned_at,
                rewrite,
                operations,
            },
        );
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

    use serde_json::Value;

    use super::OperationRecords;
    use crate::ids::RecordedAt;
    use crate::ledger::compaction::fixtures;
    use crate::ledger::compaction::fixtures::CompactionFixture;
    use crate::ledger::compaction::journal_compaction;
    use crate::ledger::compaction::journal_compaction::CompactionPreparation;
    use crate::ledger::compaction::journal_compaction::JournalCompaction;
    use crate::ledger::compaction::journal_compaction::JournalRecords;
    use crate::ledger::constants::JOURNAL_OPERATIONS_FILE_NAME;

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
        assert_eq!(fixture.journal()?, journal);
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
