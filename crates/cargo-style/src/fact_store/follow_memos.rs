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
use crate::constants::SELECT_MEMO_IDS;

/// Bytes of one finding in the temporary follow file.
#[derive(Clone, Copy)]
pub(crate) struct FollowSpan {
    offset: u64,
    size:   usize,
}

/// Keep follow payloads on disk until the reply or memo store needs each one.
pub(crate) struct FollowSpool(File);

#[derive(Debug, thiserror::Error)]
pub(crate) enum FollowSpoolFailure {
    #[error("cannot open the follow spool")]
    Open(#[source] IoError),
    #[error("cannot append to the follow spool")]
    Append(#[source] IoError),
    #[error("cannot read from the follow spool")]
    Read(#[source] IoError),
}

impl FollowSpool {
    pub(crate) fn open() -> Result<Self, FollowSpoolFailure> {
        tempfile::tempfile()
            .or_else(|_| tempfile::tempfile_in("/tmp"))
            .map(Self)
            .map_err(FollowSpoolFailure::Open)
    }

    pub(crate) fn append(&self, data: &[u8]) -> Result<FollowSpan, FollowSpoolFailure> {
        let mut file = &self.0;
        let offset = file
            .seek(SeekFrom::End(0))
            .map_err(FollowSpoolFailure::Append)?;
        file.write_all(data).map_err(FollowSpoolFailure::Append)?;
        Ok(FollowSpan {
            offset,
            size: data.len(),
        })
    }

    pub(crate) fn read(&self, span: FollowSpan) -> Result<Vec<u8>, FollowSpoolFailure> {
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

/// A ledger waiver invalidates the memo for one finding.
pub(crate) enum StoredMemo {
    Current(FollowMemo),
    Waived(String),
}

/// Record each memo until the ledger confirms that its snapshot stayed current.
#[derive(Default)]
pub(crate) struct PendingMemos {
    spool:  Option<FollowSpool>,
    rows:   BTreeMap<String, PendingMemo>,
    waived: BTreeSet<String>,
}

struct PendingMemo {
    key:    String,
    tip:    String,
    reads:  FollowSpan,
    result: FollowSpan,
}

impl PendingMemos {
    pub(crate) fn keep(&mut self, memo: StoredMemo) -> Result<(), FollowSpoolFailure> {
        let memo = match memo {
            StoredMemo::Current(memo) => memo,
            StoredMemo::Waived(id) => {
                let _ = self.waived.insert(id);
                return Ok(());
            },
        };
        if self.spool.is_none() {
            self.spool = Some(FollowSpool::open()?);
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
    pub(crate) fn lookup_memo(&mut self, unit: &str, finding: &str) -> Option<StoredMemo> {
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
    fn lookup_memo(&self, unit: &str, finding: &str) -> Result<Option<StoredMemo>, CacheFailure> {
        if matches!(self.tables.memos, StoreTable::Absent) {
            return Ok(None);
        }
        let memos = self
            .database
            .prepare_cached(SELECT_MEMO)?
            .query_row(params![unit, ProgramVersion::CURRENT.0, finding], |row| {
                Ok(StoredMemo::Current(FollowMemo {
                    finding_id: finding.to_owned(),
                    key:        row.get(0)?,
                    tip:        row.get(1)?,
                    reads:      row.get(2)?,
                    result:     row.get(3)?,
                }))
            })
            .optional()?;
        Ok(memos)
    }

    fn insert_memos(&mut self, unit: &str, pending: &PendingMemos) -> Result<(), CacheFailure> {
        // A refill can skip findings. Only an explicit waiver proves that a memo is obsolete.
        if pending.rows.is_empty() && pending.waived.is_empty() {
            return Ok(());
        }
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !pending.waived.is_empty() {
            let stored = transaction
                .prepare_cached(SELECT_MEMO_IDS)?
                .query_map([unit], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut delete = transaction.prepare_cached(DELETE_MEMO)?;
            for id in stored.iter().filter(|id| pending.waived.contains(*id)) {
                let _ = delete.execute(params![unit, id])?;
            }
        }
        if let Some(spool) = &pending.spool {
            let mut insert = transaction.prepare_cached(INSERT_MEMO)?;
            for (id, row) in &pending.rows {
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

pub(super) fn prepare_memos(database: &mut Connection) -> Result<(), CacheFailure> {
    if matches!(memo_schema(database)?, StoreTable::Absent) {
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if matches!(memo_schema(&transaction)?, StoreTable::Absent) {
            transaction.execute_batch(DROP_OLD_MEMO_TABLE)?;
            transaction.execute_batch(CREATE_MEMOS)?;
        }
        transaction.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs::File;
    use std::io;

    use rusqlite::Connection;

    use super::FollowMemo;
    use super::FollowSpool;
    use super::FollowSpoolFailure;
    use super::PendingMemos;
    use super::StoredMemo;
    use crate::constants::CREATE_MEMOS;
    use crate::fact_store::FactCache;
    use crate::fact_store::store::FactStore;
    use crate::queue::request::QueueError;

    #[test]
    fn follow_memos_survive_other_pending_sets() -> Result<(), Box<dyn Error>> {
        let database = Connection::open_in_memory()?;
        database.execute_batch(CREATE_MEMOS)?;
        let mut cache = FactCache::Open(FactStore::fixture(database)?);
        for (unit, finding, key) in [
            ("names", "first", "original"),
            ("types", "first", "other unit"),
            ("names", "second", "independent"),
            ("names", "first", "updated"),
        ] {
            let mut pending = PendingMemos::default();
            pending.keep(StoredMemo::Current(FollowMemo {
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
            let Some(StoredMemo::Current(memo)) = cache.lookup_memo(unit, finding) else {
                return Err(format!("missing memo for {unit}/{finding}").into());
            };
            assert_eq!(memo.key, expected);
            assert_eq!(memo.result, expected.as_bytes());
        }
        let mut pending = PendingMemos::default();
        pending.keep(StoredMemo::Waived("first".to_owned()))?;
        cache.store_memos("names", &pending);
        assert!(cache.lookup_memo("names", "first").is_none());
        assert!(cache.lookup_memo("names", "second").is_some());
        assert!(cache.lookup_memo("types", "first").is_some());
        Ok(())
    }

    #[test]
    fn failed_spool_append_names_the_operation() -> io::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let spool = FollowSpool(File::open(file.path())?);
        let result = spool.append(b"follow result").map_err(QueueError::from);
        assert!(matches!(
            result,
            Err(QueueError::FollowSpool(FollowSpoolFailure::Append(_)))
        ));
        assert_eq!(
            result.err().map(|error| error.to_string()).as_deref(),
            Some("cannot append to the follow spool")
        );
        Ok(())
    }
}
