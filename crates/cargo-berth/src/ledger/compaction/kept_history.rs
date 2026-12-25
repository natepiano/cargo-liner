//! Which rule keeps how many bytes of the journal in a compaction plan.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use serde::Serialize;

use super::journal_compaction::JournalRecords;
use crate::ledger::constants::LARGEST_HISTORY_ROOTS;
use crate::ledger::history::ExpiredHistory;
use crate::ledger::history::HistoryRoot;
use crate::ledger::history::RecordFacts;
use crate::ledger::history::RecordRetention;
use crate::ledger::history::RecordRoot;
use crate::ledger::history::RetentionCause;

/// The records that one cause or one root keeps.
#[derive(Clone, Copy, Debug, Serialize)]
struct RootedRecords {
    /// The records that name the root.
    direct:  JournalRecords,
    /// The records that only other records connect to the root.
    chained: JournalRecords,
}

impl RootedRecords {
    const NONE: Self = Self {
        direct:  JournalRecords::NONE,
        chained: JournalRecords::NONE,
    };

    const fn bytes(&self) -> u64 { self.direct.bytes + self.chained.bytes }
}

/// The records that `root` keeps.
#[derive(Debug, Serialize)]
struct RootRecords {
    #[serde(flatten)]
    root:    HistoryRoot,
    #[serde(flatten)]
    records: RootedRecords,
}

/// The records that a compaction plan keeps. Each one is in exactly one count of `causes` or in
/// `without_reservation`, so the sum is the number of the kept records.
#[derive(Debug, Serialize)]
pub(super) struct KeptHistory {
    /// The records that name no reservation of the journal.
    without_reservation: JournalRecords,
    /// The records of each cause. An earlier cause has the records that a later one also keeps.
    causes:              BTreeMap<RetentionCause, RootedRecords>,
    /// The roots that keep the most bytes, at most [`LARGEST_HISTORY_ROOTS`].
    largest_roots:       Vec<RootRecords>,
}

impl KeptHistory {
    /// The counts of a plan that keeps no record.
    pub(super) fn empty() -> Self {
        Self {
            without_reservation: JournalRecords::NONE,
            causes:              RetentionCause::ALL
                .map(|cause| (cause, RootedRecords::NONE))
                .into(),
            largest_roots:       Vec::new(),
        }
    }

    /// Count the `records` that `retentions` keeps. `expired` gives the root of each one.
    pub(super) fn of(
        records: &[RecordFacts],
        retentions: &[RecordRetention],
        expired: &ExpiredHistory,
    ) -> Self {
        let mut kept = Self::empty();
        let mut roots = BTreeMap::<HistoryRoot, RootedRecords>::new();
        for (ordinal, (record, retention)) in records.iter().zip(retentions).enumerate() {
            if matches!(retention, RecordRetention::Remove) {
                continue;
            }
            let bytes = record.bytes();
            match expired.record_root(ordinal) {
                RecordRoot::NoReservation => kept.without_reservation.add(bytes),
                RecordRoot::Direct(root) => {
                    kept.cause(root.cause).direct.add(bytes);
                    let root_records = roots.entry(root).or_insert(RootedRecords::NONE);
                    root_records.direct.add(bytes);
                },
                RecordRoot::Chained(root) => {
                    kept.cause(root.cause).chained.add(bytes);
                    let root_records = roots.entry(root).or_insert(RootedRecords::NONE);
                    root_records.chained.add(bytes);
                },
            }
        }
        kept.largest_roots = largest_roots(roots);
        kept
    }

    fn cause(&mut self, cause: RetentionCause) -> &mut RootedRecords {
        self.causes.entry(cause).or_insert(RootedRecords::NONE)
    }
}

fn largest_roots(roots: BTreeMap<HistoryRoot, RootedRecords>) -> Vec<RootRecords> {
    let mut roots = roots
        .into_iter()
        .map(|(root, records)| RootRecords { root, records })
        .collect::<Vec<_>>();
    roots.sort_by_key(|entry| (Reverse(entry.records.bytes()), entry.root));
    roots.truncate(LARGEST_HISTORY_ROOTS);
    roots
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::collections::BTreeSet;
    use std::error::Error;

    use serde_json::Value;

    use crate::ids::ReservationId;
    use crate::ledger::compaction::fixtures;
    use crate::ledger::compaction::fixtures::HistoryRecords;
    use crate::ledger::compaction::fixtures::Neighbors;
    use crate::ledger::compaction::fixtures::PLAN_DELAY;
    use crate::ledger::compaction::fixtures::RootCase;
    use crate::ledger::compaction::operation_records::PlannedRecords;
    use crate::ledger::constants::LARGEST_HISTORY_ROOTS;
    use crate::ledger::history::RetentionCause;
    use crate::ledger::journal::JournalEvent;
    use crate::ledger::journal::JournalOperation;

    #[test]
    fn a_plan_counts_each_kept_record_for_one_cause() -> Result<(), Box<dyn Error>> {
        let records = HistoryRecords::new()?;
        let neighbors = Neighbors::new(&records)?;
        let mut counted_causes = BTreeSet::new();
        for RootCase {
            cause, with_root, ..
        } in fixtures::root_cases(&records)?
        {
            let JournalOperation::Claim {
                reservation_id: root,
                ..
            } = with_root[0].operation
            else {
                return Err("each case starts with the claim of a root".into());
            };
            let unnamed_records = with_root
                .iter()
                .filter(|event| {
                    matches!(
                        event.operation,
                        JournalOperation::ClearSessionSelection { .. }
                    )
                })
                .count();
            // The refusal names the root, and it connects the claim and the release of `chained`.
            let chained = ReservationId::new();
            let direct_records = with_root.len() - unnamed_records + 1;
            let connection = vec![records.record(&fixtures::refusal(&[root, chained]))?];
            let history = [records.finished(chained)?, with_root, connection].concat();
            let kept_history = kept_history_counts(&records, neighbors.around(&history))?;

            // The name of a case can have a note after the cause.
            let cause = cause.split(' ').next().ok_or("each case has a cause")?;
            // The last record is a live claim.
            let mut expected = BTreeMap::from([("active", [1, 0])]);
            let [direct, chained] = expected.entry(cause).or_default();
            *direct += u64::try_from(direct_records)?;
            *chained += 2;
            assert_eq!(cause_records(&kept_history)?, expected);
            assert_eq!(
                kept_history["without_reservation"]["records"],
                unnamed_records
            );
            counted_causes.insert(cause);
        }

        let [last, chained] = [(); 2].map(|()| ReservationId::new());
        let mut events = records.finished(chained)?;
        events.extend([
            records.claim(last),
            records.record(&fixtures::refusal(&[last, chained]))?,
            records.release(last)?,
        ]);
        let kept_history = kept_history_counts(&records, events)?;
        assert_eq!(
            cause_records(&kept_history)?,
            BTreeMap::from([("final_record", [3, 2])])
        );
        counted_causes.insert("final_record");
        assert_eq!(counted_causes.len(), RetentionCause::ALL.len());
        Ok(())
    }

    #[test]
    fn a_plan_names_the_root_of_a_chain() -> Result<(), Box<dyn Error>> {
        let records = HistoryRecords::new()?;
        let [live, between, end] = [(); 3].map(|()| ReservationId::new());
        let mut events = [records.finished(between)?, records.finished(end)?].concat();
        events.push(records.record(&fixtures::refusal(&[between, end]))?);
        let chained_records = events.len();
        events.push(records.claim(live));
        events.push(records.record(&fixtures::refusal(&[live, between]))?);
        let direct_records = events.len() - chained_records;

        let kept_history = kept_history_counts(&records, events)?;
        assert_eq!(
            cause_records(&kept_history)?,
            BTreeMap::from([(
                "active",
                [
                    u64::try_from(direct_records)?,
                    u64::try_from(chained_records)?
                ]
            )])
        );
        let [root] = largest_roots(&kept_history)? else {
            return Err("one reservation keeps every record".into());
        };
        assert_eq!(root["reservation_id"], serde_json::json!(live));
        assert_eq!(root["cause"], "active");
        assert_eq!(root["direct"]["records"], direct_records);
        assert_eq!(root["chained"]["records"], chained_records);
        let fields = root.as_object().ok_or("a root is an object")?.keys();
        assert_eq!(
            fields.map(String::as_str).collect::<BTreeSet<_>>(),
            BTreeSet::from(["cause", "chained", "direct", "reservation_id"])
        );
        Ok(())
    }

    #[test]
    fn a_plan_names_only_the_largest_roots() -> Result<(), Box<dyn Error>> {
        let records = HistoryRecords::new()?;
        let live = [(); LARGEST_HISTORY_ROOTS + 1].map(|()| ReservationId::new());
        let largest = live[LARGEST_HISTORY_ROOTS];
        let mut events = live.iter().map(|id| records.claim(*id)).collect::<Vec<_>>();
        events.push(records.record(&fixtures::renewal(largest))?);

        let kept_history = kept_history_counts(&records, events)?;
        let roots = largest_roots(&kept_history)?;
        assert_eq!(roots.len(), LARGEST_HISTORY_ROOTS);
        assert_eq!(roots[0]["reservation_id"], serde_json::json!(largest));
        Ok(())
    }

    /// The wire form of the kept history counts. Their sum must be the records that the plan keeps.
    fn kept_history_counts(
        records: &HistoryRecords,
        events: Vec<JournalEvent>,
    ) -> Result<Value, Box<dyn Error>> {
        let (repository, journal, _) = fixtures::repository_journal(events)?;
        let planned_records =
            PlannedRecords::of_journal(&journal, repository, &records.later_by(PLAN_DELAY))?;
        let kept_history = serde_json::to_value(&planned_records.kept_history)?;
        let operations = serde_json::to_value(&planned_records.operations)?;
        for unit in ["records", "bytes"] {
            let remaining = operations
                .as_array()
                .ok_or("the counts have each operation")?
                .iter()
                .map(|operation| operation["remaining"][unit].as_u64())
                .sum::<Option<u64>>();
            let counted = kept_history["causes"]
                .as_object()
                .ok_or("the counts have each cause")?
                .values()
                .flat_map(|cause| ["direct", "chained"].map(|part| cause[part][unit].as_u64()))
                .chain([kept_history["without_reservation"][unit].as_u64()])
                .sum::<Option<u64>>();
            assert!(remaining.is_some());
            assert_eq!(counted, remaining, "{unit}");
        }
        Ok(kept_history)
    }

    /// The direct and the chained records of each cause that keeps a record.
    fn cause_records(kept_history: &Value) -> Result<BTreeMap<&str, [u64; 2]>, Box<dyn Error>> {
        let mut causes = BTreeMap::new();
        for (name, cause) in kept_history["causes"]
            .as_object()
            .ok_or("the counts have each cause")?
        {
            let direct = cause["direct"]["records"]
                .as_u64()
                .ok_or("a cause counts its direct records")?;
            let chained = cause["chained"]["records"]
                .as_u64()
                .ok_or("a cause counts its chained records")?;
            if direct + chained > 0 {
                causes.insert(name.as_str(), [direct, chained]);
            }
        }
        Ok(causes)
    }

    fn largest_roots(kept_history: &Value) -> Result<&[Value], Box<dyn Error>> {
        Ok(kept_history["largest_roots"]
            .as_array()
            .map(Vec::as_slice)
            .ok_or("the counts name the roots")?)
    }
}
