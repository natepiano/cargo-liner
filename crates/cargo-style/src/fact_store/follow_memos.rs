//! Store the current follow memos of each unit.

use std::collections::BTreeMap;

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
use crate::constants::SELECT_MEMO_IDS;
use crate::constants::SELECT_MEMOS;

/// A stored follow memo: the result of one finding's follow, the tip it was read at, and the
/// tip reads that the result depends on.
pub(crate) struct StoredMemo {
    pub(crate) finding_id: String,
    pub(crate) key:        String,
    pub(crate) tip:        String,
    pub(crate) reads:      String,
    pub(crate) result:     Vec<u8>,
}

/// The follow memos of the current program, or the reason they cannot be read.
pub(crate) enum CachedMemos {
    Found(Vec<StoredMemo>),
    Unavailable,
}

impl FactCache {
    pub(crate) fn lookup_memos(&mut self, unit: &str) -> CachedMemos {
        let Self::Open(store) = self else {
            return CachedMemos::Unavailable;
        };
        match store.lookup_memos(unit) {
            Ok(found) => CachedMemos::Found(found),
            Err(reason) => {
                *self = Self::Unavailable(reason);
                CachedMemos::Unavailable
            },
        }
    }

    pub(crate) fn store_memos(&mut self, unit: &str, rows: &BTreeMap<String, StoredMemo>) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert_memos(unit, rows)
        {
            *self = Self::Unavailable(reason);
        }
    }
}

impl FactStore {
    fn lookup_memos(&self, unit: &str) -> Result<Vec<StoredMemo>, CacheFailure> {
        if matches!(self.tables.memos, StoreTable::Absent) {
            return Ok(Vec::new());
        }
        self.access.verify()?;
        let memos = self
            .database
            .prepare_cached(SELECT_MEMOS)?
            .query_map(params![unit, ProgramVersion::CURRENT.0], |row| {
                Ok(StoredMemo {
                    finding_id: row.get(0)?,
                    key:        row.get(1)?,
                    tip:        row.get(2)?,
                    reads:      row.get(3)?,
                    result:     row.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        self.access.verify()?;
        Ok(memos)
    }

    fn insert_memos(
        &mut self,
        unit: &str,
        rows: &BTreeMap<String, StoredMemo>,
    ) -> Result<(), CacheFailure> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let stored = transaction
                .prepare_cached(SELECT_MEMO_IDS)?
                .query_map([unit], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut delete = transaction.prepare_cached(DELETE_MEMO)?;
            for id in stored.iter().filter(|id| !rows.contains_key(*id)) {
                let _ = delete.execute(params![unit, id])?;
            }
            let mut insert = transaction.prepare_cached(INSERT_MEMO)?;
            for row in rows.values() {
                let _ = insert.execute(params![
                    unit,
                    row.finding_id,
                    ProgramVersion::CURRENT.0,
                    row.key,
                    row.tip,
                    row.reads,
                    row.result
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
