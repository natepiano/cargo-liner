//! Store the coverage cells of each request.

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

/// One cell summary to store: the request shape it answers and its key.
pub(crate) struct CellRow<'a> {
    pub(crate) request: &'a str,
    pub(crate) key:     &'a str,
    pub(crate) reads:   &'a str,
    pub(crate) summary: &'a [u8],
}

impl FactCache {
    pub(crate) fn lookup_cells(&mut self, request: &str, key: &str) -> CachedCells {
        self.lookup(CachedCells::Missing(Miss::Unavailable), |store| {
            store.lookup_cells(request, key)
        })
    }

    pub(crate) fn store_cells(&mut self, row: &CellRow<'_>) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert_cells(row)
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

    fn insert_cells(&mut self, row: &CellRow<'_>) -> Result<(), CacheFailure> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = transaction.prepare_cached(INSERT_CELLS)?.execute(params![
            row.request,
            ProgramVersion::CURRENT.0,
            row.key,
            row.reads,
            row.summary
        ])?;
        transaction.commit()?;
        Ok(())
    }
}
