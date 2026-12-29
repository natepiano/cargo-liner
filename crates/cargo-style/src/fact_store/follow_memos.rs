//! Store the current follow memos of each unit.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Error as IoError;
use std::io::Read as _;
use std::io::Seek as _;
use std::io::SeekFrom;
use std::io::Write as _;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::TransactionBehavior;
use rusqlite::params;

use super::store::CacheFailure;
use super::store::FactCache;
use super::store::FactStore;
use super::store::ProgramVersion;
use super::store::StoreTable;
use crate::constants::CREATE_MEMOS;
use crate::constants::DELETE_MEMO;
use crate::constants::DROP_OLD_MEMO_TABLE;
use crate::constants::INSERT_MEMO;
use crate::constants::MEMO_SCHEMA_CURRENT;
use crate::constants::SELECT_MEMO;
use crate::constants::UPDATE_MEMO_TIP;

#[derive(Clone, Copy)]
struct PendingSpan {
    offset: u64,
    size:   usize,
}

struct PendingSpool(File);

#[derive(Debug, thiserror::Error)]
pub(crate) enum FollowSpoolFailure {
    #[error("cannot open the follow spool")]
    Open(#[source] IoError),
    #[error("cannot append to the follow spool")]
    Append(#[source] IoError),
    #[error("cannot read from the follow spool")]
    Read(#[source] IoError),
}

impl PendingSpool {
    fn open() -> Result<Self, FollowSpoolFailure> {
        tempfile::tempfile()
            .or_else(|_| tempfile::tempfile_in("/tmp"))
            .map(Self)
            .map_err(FollowSpoolFailure::Open)
    }

    fn append(&self, data: &[u8]) -> Result<PendingSpan, FollowSpoolFailure> {
        let mut file = &self.0;
        let offset = file
            .seek(SeekFrom::End(0))
            .map_err(FollowSpoolFailure::Append)?;
        file.write_all(data).map_err(FollowSpoolFailure::Append)?;
        Ok(PendingSpan {
            offset,
            size: data.len(),
        })
    }

    fn read(&self, span: PendingSpan) -> Result<Vec<u8>, FollowSpoolFailure> {
        let mut file = &self.0;
        file.seek(SeekFrom::Start(span.offset))
            .map_err(FollowSpoolFailure::Read)?;
        let mut data = vec![0; span.size];
        file.read_exact(&mut data)
            .map_err(FollowSpoolFailure::Read)?;
        Ok(data)
    }
}

/// A stored follow memo: the result of one finding's follow, the tip it was read at, and the
/// tip reads that the result depends on.
pub(crate) struct FollowMemo {
    pub(crate) finding_id: String,
    pub(crate) key:        String,
    pub(crate) tip:        String,
    pub(crate) reads:      String,
    pub(crate) result:     Vec<u8>,
}

/// The change for one finding after a consistent ledger read.
pub(crate) enum MemoUpdate {
    Store(FollowMemo),
    Advance {
        finding_id: String,
        key:        String,
        previous:   String,
        tip:        String,
    },
    Remove(String),
}

/// Record each memo until the ledger confirms that its snapshot stayed current.
#[derive(Default)]
pub(crate) struct PendingMemos {
    spool:    Option<PendingSpool>,
    rows:     BTreeMap<String, PendingMemo>,
    advances: BTreeMap<String, ValidatedTip>,
    removals: BTreeSet<String>,
}

struct ValidatedTip {
    key:      String,
    previous: String,
    tip:      String,
}

#[cfg(test)]
impl From<File> for PendingMemos {
    fn from(file: File) -> Self {
        Self {
            spool: Some(PendingSpool(file)),
            ..Self::default()
        }
    }
}

struct PendingMemo {
    key:    String,
    tip:    String,
    reads:  PendingSpan,
    result: PendingSpan,
}

impl PendingMemos {
    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.advances.is_empty() && self.removals.is_empty()
    }

    pub(crate) fn needs_writer(&self, cache: &mut FactCache, unit: &str) -> bool {
        if self
            .rows
            .keys()
            .chain(self.advances.keys())
            .any(|id| !self.removals.contains(id))
        {
            return true;
        }
        // Keep all removal IDs for the transaction, including any late insertions.
        !self.removals.is_empty()
            && cache.lookup(true, |store| {
                if store.tables.memos == StoreTable::Present {
                    let mut query = store.database.prepare(
                        "SELECT 1 FROM follow_memos WHERE unit = ?1 AND finding_id = ?2",
                    )?;
                    for id in &self.removals {
                        if query.exists(params![unit, id])? {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            })
    }

    pub(crate) fn discard(&mut self, id: &str) {
        let _ = self.rows.remove(id);
        let _ = self.advances.remove(id);
    }

    pub(crate) fn keep(&mut self, memo: MemoUpdate) -> Result<(), FollowSpoolFailure> {
        let memo = match memo {
            MemoUpdate::Store(memo) => memo,
            MemoUpdate::Advance {
                finding_id,
                key,
                previous,
                tip,
            } => {
                let _ = self
                    .advances
                    .insert(finding_id, ValidatedTip { key, previous, tip });
                return Ok(());
            },
            MemoUpdate::Remove(id) => {
                let _ = self.removals.insert(id);
                return Ok(());
            },
        };
        if self.spool.is_none() {
            self.spool = Some(PendingSpool::open()?);
        }
        if let Some(spool) = &self.spool {
            let _ = self.rows.insert(
                memo.finding_id,
                PendingMemo {
                    key:    memo.key,
                    tip:    memo.tip,
                    reads:  spool.append(memo.reads.as_bytes())?,
                    result: spool.append(&memo.result)?,
                },
            );
        }
        Ok(())
    }
}

impl FactCache {
    #[cfg(test)]
    pub(crate) fn memo_fixture() -> Result<Self, CacheFailure> {
        let database = Connection::open_in_memory()?;
        database.execute_batch(CREATE_MEMOS)?;
        Ok(Self::Open(FactStore::fixture(database)?))
    }

    pub(crate) fn lookup_memo(&mut self, unit: &str, finding: &str) -> Option<FollowMemo> {
        self.lookup(None, |store| store.lookup_memo(unit, finding))
    }

    pub(crate) fn store_memos(&mut self, unit: &str, pending: &PendingMemos) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert_memos(unit, pending)
        {
            *self = Self::Unavailable(reason);
        }
    }
}

impl FactStore {
    fn lookup_memo(&self, unit: &str, finding: &str) -> Result<Option<FollowMemo>, CacheFailure> {
        if matches!(self.tables.memos, StoreTable::Absent) {
            return Ok(None);
        }
        let memos = self
            .database
            .prepare_cached(SELECT_MEMO)?
            .query_row(params![unit, ProgramVersion::CURRENT.0, finding], |row| {
                Ok(FollowMemo {
                    finding_id: finding.to_owned(),
                    key:        row.get(0)?,
                    tip:        row.get(1)?,
                    reads:      row.get(2)?,
                    result:     row.get(3)?,
                })
            })
            .optional()?;
        Ok(memos)
    }

    fn insert_memos(&mut self, unit: &str, pending: &PendingMemos) -> Result<(), CacheFailure> {
        if pending.is_empty() {
            return Ok(());
        }
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !pending.removals.is_empty() {
            let mut delete = transaction.prepare_cached(DELETE_MEMO)?;
            for id in &pending.removals {
                let _ = delete.execute(params![unit, id])?;
            }
        }
        if !pending.advances.is_empty() {
            let mut advance = transaction.prepare_cached(UPDATE_MEMO_TIP)?;
            for (id, change) in &pending.advances {
                let _ = advance.execute(params![
                    unit,
                    id,
                    ProgramVersion::CURRENT.0,
                    change.key,
                    change.previous,
                    change.tip
                ])?;
            }
        }
        if let Some(spool) = &pending.spool {
            let mut insert = transaction.prepare_cached(INSERT_MEMO)?;
            for (id, row) in &pending.rows {
                if pending.removals.contains(id) {
                    continue;
                }
                let reads = spool.read(row.reads)?;
                let _ = insert.execute(params![
                    unit,
                    id,
                    ProgramVersion::CURRENT.0,
                    row.key,
                    row.tip,
                    std::str::from_utf8(&reads).map_err(IoError::other)?,
                    spool.read(row.result)?
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

/// The old memo table has no unit column and its rows cannot be reused.
pub(super) fn memo_schema(database: &Connection) -> Result<StoreTable, CacheFailure> {
    Ok(
        if database
            .query_row(MEMO_SCHEMA_CURRENT, [], |_| Ok(()))
            .optional()?
            .is_some()
        {
            StoreTable::Present
        } else {
            StoreTable::Absent
        },
    )
}

pub(super) fn prepare_memos(database: &Connection) -> Result<(), CacheFailure> {
    if matches!(memo_schema(database)?, StoreTable::Absent) {
        database.execute_batch(DROP_OLD_MEMO_TABLE)?;
        database.execute_batch(CREATE_MEMOS)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::FollowMemo;
    use super::MemoUpdate;
    use super::PendingMemos;
    use crate::fact_store::FactCache;

    #[test]
    fn follow_memos_survive_other_pending_sets() -> Result<(), Box<dyn Error>> {
        let mut cache = FactCache::memo_fixture()?;
        for (unit, finding, key) in [
            ("names", "first", "original"),
            ("types", "first", "other unit"),
            ("names", "second", "independent"),
            ("names", "first", "updated"),
        ] {
            let mut pending = PendingMemos::default();
            pending.keep(MemoUpdate::Store(FollowMemo {
                finding_id: finding.to_owned(),
                key:        key.to_owned(),
                tip:        "tip".to_owned(),
                reads:      "[]".to_owned(),
                result:     key.as_bytes().to_vec(),
            }))?;
            cache.store_memos(unit, &pending);
        }
        cache.store_memos("names", &PendingMemos::default());
        for (unit, finding, expected) in [
            ("names", "second", "independent"),
            ("names", "first", "updated"),
            ("types", "first", "other unit"),
        ] {
            let Some(memo) = cache.lookup_memo(unit, finding) else {
                return Err(format!("missing memo for {unit}/{finding}").into());
            };
            assert_eq!(memo.key, expected);
            assert_eq!(memo.result, expected.as_bytes());
        }
        check_delayed_advances(&mut cache)?;
        let mut pending = PendingMemos::default();
        pending.keep(MemoUpdate::Remove("first".to_owned()))?;
        let first = cache
            .lookup_memo("names", "first")
            .ok_or("missing first memo")?;
        pending.keep(MemoUpdate::Store(first))?;
        cache.store_memos("names", &pending);
        assert!(cache.lookup_memo("names", "first").is_none());
        assert!(cache.lookup_memo("names", "second").is_some());
        assert!(cache.lookup_memo("types", "first").is_some());
        Ok(())
    }

    #[test]
    fn failed_removal_lookup_requires_a_writer() -> Result<(), Box<dyn Error>> {
        let mut cache = FactCache::memo_fixture()?;
        let mut pending = PendingMemos::default();
        pending.keep(MemoUpdate::Remove("closed".to_owned()))?;
        assert!(!pending.needs_writer(&mut cache, "names"));
        let FactCache::Open(store) = &cache else {
            return Err("missing memo store".into());
        };
        store.database.execute_batch("DROP TABLE follow_memos")?;
        assert!(pending.needs_writer(&mut cache, "names"));
        assert!(matches!(cache, FactCache::Unavailable(_)));
        assert!(pending.removals.contains("closed"));
        Ok(())
    }

    fn check_delayed_advances(cache: &mut FactCache) -> Result<(), Box<dyn Error>> {
        enum Writer {
            AdvanceOnly,
            Other,
            Same,
        }
        let original_key = "original key";
        let original_tip = "original tip";
        for (finding, key, tip, writer) in [
            (
                "advance only",
                original_key,
                "advanced tip",
                Writer::AdvanceOnly,
            ),
            ("changed key", "replacement", original_tip, Writer::Other),
            (
                "changed tip",
                original_key,
                "replacement tip",
                Writer::Other,
            ),
            ("same set", original_key, original_tip, Writer::Same),
        ] {
            let original = FollowMemo {
                finding_id: finding.to_owned(),
                key:        original_key.to_owned(),
                tip:        original_tip.to_owned(),
                reads:      "[]".to_owned(),
                result:     b"original".to_vec(),
            };
            let mut initial = PendingMemos::default();
            initial.keep(MemoUpdate::Store(original))?;
            cache.store_memos("names", &initial);
            let validated = cache
                .lookup_memo("names", finding)
                .ok_or("missing original memo")?;
            let mut delayed = PendingMemos::default();
            delayed.keep(MemoUpdate::Advance {
                finding_id: validated.finding_id,
                key:        validated.key,
                previous:   validated.tip,
                tip:        "advanced tip".to_owned(),
            })?;

            let reads = serde_json::to_string(&[finding])?;
            let replacement = MemoUpdate::Store(FollowMemo {
                finding_id: finding.to_owned(),
                key:        key.to_owned(),
                tip:        tip.to_owned(),
                reads:      reads.clone(),
                result:     finding.as_bytes().to_vec(),
            });
            match writer {
                Writer::AdvanceOnly => {},
                Writer::Same => delayed.keep(replacement)?,
                Writer::Other => {
                    let mut other = PendingMemos::default();
                    other.keep(replacement)?;
                    cache.store_memos("names", &other);
                },
            }
            assert!(delayed.needs_writer(cache, "names"));
            cache.store_memos("names", &delayed);
            let stored = cache
                .lookup_memo("names", finding)
                .ok_or("missing replacement memo")?;
            assert_eq!(stored.key, key, "{finding}");
            assert_eq!(stored.tip, tip, "{finding}");
            if matches!(writer, Writer::AdvanceOnly) {
                assert_eq!(stored.reads, validated.reads);
                assert_eq!(stored.result, validated.result);
            } else {
                assert_eq!(stored.reads, reads, "{finding}");
                assert_eq!(stored.result, finding.as_bytes(), "{finding}");
            }
        }
        Ok(())
    }
}
