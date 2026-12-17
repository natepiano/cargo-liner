//! Store proposal path text from document history.

use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use rusqlite::params;

use super::store::CacheFailure;
use super::store::CachedFact;
use super::store::FactCache;
use super::store::FactStore;
use super::store::ProgramVersion;
use super::store::StoreTable;
use crate::constants::INSERT_HISTORY;
use crate::constants::SELECT_HISTORY;

impl FactCache {
    pub(crate) fn lookup_history(&mut self, document: &str, refs: &str) -> CachedFact {
        self.lookup(CachedFact::Unavailable, |store| {
            store.lookup_history(document, refs)
        })
    }

    pub(crate) fn store_history(&mut self, document: &str, refs: &str, folders: &str) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert_history(document, refs, folders)
        {
            *self = Self::Unavailable(reason);
        }
    }
}

impl FactStore {
    fn lookup_history(&self, document: &str, refs: &str) -> Result<CachedFact, CacheFailure> {
        if matches!(self.tables.histories, StoreTable::Absent) {
            return Ok(CachedFact::Missing);
        }
        let folders = self
            .database
            .prepare_cached(SELECT_HISTORY)?
            .query_row(params![document, ProgramVersion::CURRENT.0, refs], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        Ok(folders.map_or(CachedFact::Missing, CachedFact::Found))
    }

    fn insert_history(
        &mut self,
        document: &str,
        refs: &str,
        folders: &str,
    ) -> Result<(), CacheFailure> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = transaction
            .prepare_cached(INSERT_HISTORY)?
            .execute(params![document, ProgramVersion::CURRENT.0, refs, folders])?;
        transaction.commit()?;
        Ok(())
    }
}
