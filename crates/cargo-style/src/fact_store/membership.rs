//! Store coverage membership.

use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use rusqlite::params;

use super::store::CacheFailure;
use super::store::CachedFact;
use super::store::FactCache;
use super::store::FactStore;
use super::store::ProgramVersion;
use super::store::StoreTable;
use crate::constants::INSERT_MEMBERSHIP;
use crate::constants::SELECT_MEMBERSHIP;

impl FactCache {
    pub(crate) fn lookup_membership(&mut self, key: &str) -> CachedFact {
        let Self::Open(store) = self else {
            return CachedFact::Unavailable;
        };
        match store.lookup_membership(key) {
            Ok(found) => found,
            Err(reason) => {
                *self = Self::Unavailable(reason);
                CachedFact::Unavailable
            },
        }
    }

    pub(crate) fn store_membership(&mut self, key: &str, membership: &str) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert_membership(key, membership)
        {
            *self = Self::Unavailable(reason);
        }
    }
}

impl FactStore {
    fn lookup_membership(&self, key: &str) -> Result<CachedFact, CacheFailure> {
        if matches!(self.tables.membership, StoreTable::Absent) {
            return Ok(CachedFact::Missing);
        }
        self.access.verify()?;
        let membership = self
            .database
            .prepare_cached(SELECT_MEMBERSHIP)?
            .query_row(params![key, ProgramVersion::CURRENT.0], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        self.access.verify()?;
        Ok(membership.map_or(CachedFact::Missing, CachedFact::Found))
    }

    fn insert_membership(&mut self, key: &str, membership: &str) -> Result<(), CacheFailure> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = transaction
            .prepare_cached(INSERT_MEMBERSHIP)?
            .execute(params![key, ProgramVersion::CURRENT.0, membership])?;
        transaction.commit()?;
        Ok(())
    }
}
