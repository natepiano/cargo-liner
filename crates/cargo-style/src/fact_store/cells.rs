//! Store the coverage cells of each request.

use std::collections::BTreeMap;

use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use rusqlite::params;

use super::store::CacheFailure;
use super::store::FactCache;
use super::store::FactStore;
use super::store::ProgramVersion;
use super::store::StoreTable;
use crate::constants::INSERT_CELLS;
use crate::constants::SELECT_CELLS;
use crate::stage_times::Miss;

/// A stored cell summary and the Git reads that produced it.
pub(crate) struct StoredCells {
    pub(crate) reads:   String,
    pub(crate) summary: Vec<u8>,
}

/// The storage state of one requested cell summary at the current program version.
pub(crate) enum CachedCells {
    Found(StoredCells),
    Missing(Miss),
}

/// One replacement in the transaction for a stable ledger snapshot.
pub(crate) struct CellRow {
    pub(crate) request: String,
    pub(crate) key:     String,
    pub(crate) reads:   String,
    pub(crate) summary: Vec<u8>,
}

pub(crate) enum CellSnapshot {
    Unavailable,
    Read {
        rows:    BTreeMap<String, CachedCells>,
        removed: Vec<(String, Vec<u8>)>,
    },
}
impl FactCache {
    pub(crate) fn lookup_cells(&mut self, request: &str, key: &str) -> CachedCells {
        self.lookup(CachedCells::Missing(Miss::Unavailable), |store| {
            store.lookup_cells(request, key)
        })
    }

    /// Read every rule in one lookup so a concurrent checkpoint retries the whole set.
    pub(crate) fn rule_cells(&mut self, keys: &BTreeMap<String, String>) -> CellSnapshot {
        if matches!(self, Self::Unavailable(CacheFailure::MissingStore { .. })) {
            return CellSnapshot::Read {
                rows:    keys
                    .keys()
                    .map(|key| (key.clone(), CachedCells::Missing(Miss::Unavailable)))
                    .collect(),
                removed: Vec::new(),
            };
        }
        self.lookup(CellSnapshot::Unavailable, |store| {
            let mut saved = BTreeMap::new();
            let mut removed = Vec::new();
            if matches!(store.tables.cells, StoreTable::Present) {
                let mut statement = store.database.prepare(
                    r#"SELECT request,program_version,summary_key,commits,summary,typeof(request),CAST(request AS BLOB)
                       FROM cell_summaries WHERE CAST(request AS TEXT) GLOB '{"command":"cells","rule":*'"#,
                )?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    let Ok(request) = row.get::<_, String>(0) else {
                        removed.push((row.get(5)?, row.get(6)?));
                        continue;
                    };
                    let Some(key) = keys.get(&request) else {
                        removed.push((row.get(5)?, request.into_bytes()));
                        continue;
                    };
                    let value = if row.get::<_, String>(1).as_deref() == Ok(ProgramVersion::CURRENT.0)
                        && row.get::<_, String>(2).as_ref() == Ok(key) {
                        match (row.get(3), row.get(4)) {
                            (Ok(reads), Ok(summary)) => CachedCells::Found(StoredCells { reads, summary }),
                            _ => CachedCells::Missing(Miss::InvalidData),
                        }
                    } else {
                        CachedCells::Missing(Miss::InputsChanged)
                    };
                    let _ = saved.insert(request, value);
                }
            }
            Ok(CellSnapshot::Read { rows: saved, removed })
        })
    }

    pub(crate) fn store_cells(&mut self, rows: &[CellRow], removed: &[(String, Vec<u8>)]) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert_cells(rows, removed)
        {
            *self = Self::Unavailable(reason);
        }
    }
}

impl FactStore {
    fn lookup_cells(&self, request: &str, key: &str) -> Result<CachedCells, CacheFailure> {
        if matches!(self.tables.cells, StoreTable::Absent) {
            return Ok(CachedCells::Missing(Miss::NoEntry));
        }
        let stored = self
            .database
            .prepare_cached(SELECT_CELLS)?
            .query_row(params![request, ProgramVersion::CURRENT.0, key], |row| {
                if !row.get::<_, bool>(0)? {
                    return Ok(CachedCells::Missing(Miss::InputsChanged));
                }
                Ok(CachedCells::Found(StoredCells {
                    reads:   row.get(1)?,
                    summary: row.get(2)?,
                }))
            })
            .optional()?;
        Ok(stored.unwrap_or(CachedCells::Missing(Miss::NoEntry)))
    }

    fn insert_cells(
        &mut self,
        rows: &[CellRow],
        removed: &[(String, Vec<u8>)],
    ) -> Result<(), CacheFailure> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if rows
            .iter()
            .any(|row| row.request.starts_with(r#"{"command":"cells","rule":"#))
        {
            let _ = transaction.execute(
                "DELETE FROM cell_summaries WHERE request=?1",
                [r#"{"command":"cells"}"#],
            )?;
        }
        for (kind, request) in removed {
            let _ = transaction.execute(
                "DELETE FROM cell_summaries WHERE typeof(request)=?1 AND CAST(request AS BLOB)=?2",
                params![kind, request],
            )?;
        }
        for row in rows {
            let _ = transaction.prepare_cached(INSERT_CELLS)?.execute(params![
                row.request,
                ProgramVersion::CURRENT.0,
                row.key,
                row.reads,
                row.summary
            ])?;
        }
        transaction.commit()?;
        Ok(())
    }
}
