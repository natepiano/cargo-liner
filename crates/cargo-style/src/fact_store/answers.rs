//! Store the last answer of each unit.

use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use rusqlite::params;

use super::store::CacheFailure;
use super::store::FactCache;
use super::store::FactStore;
use super::store::ProgramVersion;
use super::store::StoreTable;
use crate::constants::INSERT_ANSWER;
use crate::constants::SELECT_ANSWER;

/// A stored `next` answer: the commit resolutions and outside reads it made, and its reply.
pub(crate) struct StoredAnswer {
    pub(crate) commits: String,
    pub(crate) reads:   String,
    pub(crate) reply:   Vec<u8>,
}

/// The storage state of one unit's `next` answer under one key at the current program.
pub(crate) enum CachedAnswer {
    Found(StoredAnswer),
    Missing,
    Unavailable,
}

/// One `next` answer to store for a unit.
pub(crate) struct AnswerRow<'a> {
    pub(crate) unit:    &'a str,
    pub(crate) key:     &'a str,
    pub(crate) commits: &'a str,
    pub(crate) reads:   &'a str,
    pub(crate) reply:   &'a [u8],
}

impl FactCache {
    pub(crate) fn lookup_answer(&mut self, unit: &str, key: &str) -> CachedAnswer {
        let Self::Open(store) = self else {
            return CachedAnswer::Unavailable;
        };
        match store.lookup_answer(unit, key) {
            Ok(found) => found,
            Err(reason) => {
                *self = Self::Unavailable(reason);
                CachedAnswer::Unavailable
            },
        }
    }

    pub(crate) fn store_answer(&mut self, row: &AnswerRow<'_>) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert_answer(row)
        {
            *self = Self::Unavailable(reason);
        }
    }
}

impl FactStore {
    fn lookup_answer(&self, unit: &str, key: &str) -> Result<CachedAnswer, CacheFailure> {
        if matches!(self.tables.answers, StoreTable::Absent) {
            return Ok(CachedAnswer::Missing);
        }
        self.access.verify()?;
        let stored = self
            .database
            .prepare_cached(SELECT_ANSWER)?
            .query_row(params![unit, ProgramVersion::CURRENT.0, key], |row| {
                Ok(StoredAnswer {
                    commits: row.get(0)?,
                    reads:   row.get(1)?,
                    reply:   row.get(2)?,
                })
            })
            .optional()?;
        self.access.verify()?;
        Ok(stored.map_or(CachedAnswer::Missing, CachedAnswer::Found))
    }

    fn insert_answer(&mut self, row: &AnswerRow<'_>) -> Result<(), CacheFailure> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = transaction.prepare_cached(INSERT_ANSWER)?.execute(params![
            row.unit,
            ProgramVersion::CURRENT.0,
            row.key,
            row.commits,
            row.reads,
            row.reply
        ])?;
        transaction.commit()?;
        Ok(())
    }
}
