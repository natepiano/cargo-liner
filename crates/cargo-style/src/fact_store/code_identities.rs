//! Store Rust code identities by blob and program version.

use std::collections::HashMap;

use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use rusqlite::params;
use serde::Deserialize;
use serde::Serialize;

use super::store::CacheFailure;
use super::store::FactCache;
use super::store::FactStore;
use super::store::ProgramVersion;
use super::store::StoreTable;
use crate::constants::INSERT_CODE_IDENTITY;
use crate::constants::SELECT_CODE_IDENTITY;

/// The code identity of a Rust blob, or the reason it has no identity.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BlobCodeIdentity {
    Digest(String),
    UnreadableTokens,
    NotUtf8,
}

/// The cache result for a blob's code identity at the current program version.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CachedCodeIdentity {
    Found(BlobCodeIdentity),
    Missing,
    Unavailable,
}

impl FactCache {
    pub(crate) fn lookup_code_identity(&mut self, blob: &str) -> CachedCodeIdentity {
        let Self::Open(store) = self else {
            return CachedCodeIdentity::Unavailable;
        };
        match store.lookup_code_identity(blob) {
            Ok(found) => found,
            Err(reason) => {
                *self = Self::Unavailable(reason);
                CachedCodeIdentity::Unavailable
            },
        }
    }

    pub(crate) fn store_code_identities(&mut self, identities: &HashMap<String, BlobCodeIdentity>) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert_code_identities(identities)
        {
            *self = Self::Unavailable(reason);
        }
    }
}

impl FactStore {
    fn lookup_code_identity(&self, blob: &str) -> Result<CachedCodeIdentity, CacheFailure> {
        if matches!(self.tables.identities, StoreTable::Absent) {
            return Ok(CachedCodeIdentity::Missing);
        }
        self.access.verify()?;
        let identity = self
            .database
            .prepare_cached(SELECT_CODE_IDENTITY)?
            .query_row(params![blob, ProgramVersion::CURRENT.0], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        self.access.verify()?;
        Ok(match identity {
            Some(identity) => CachedCodeIdentity::Found(serde_json::from_str(&identity)?),
            None => CachedCodeIdentity::Missing,
        })
    }

    fn insert_code_identities(
        &mut self,
        identities: &HashMap<String, BlobCodeIdentity>,
    ) -> Result<(), CacheFailure> {
        if identities.is_empty() {
            return Ok(());
        }
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut insert = transaction.prepare_cached(INSERT_CODE_IDENTITY)?;
            for (blob, identity) in identities {
                let _ = insert.execute(params![
                    blob,
                    ProgramVersion::CURRENT.0,
                    serde_json::to_string(identity)?,
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::error::Error;

    use rusqlite::Connection;
    use rusqlite::params;

    use super::BlobCodeIdentity;
    use super::CachedCodeIdentity;
    use crate::constants::CREATE_CODE_IDENTITIES;
    use crate::constants::INSERT_CODE_IDENTITY;
    use crate::fact_store::FactCache;
    use crate::fact_store::store::FactStore;

    #[test]
    fn each_code_identity_reads_back_only_at_its_program_version() -> Result<(), Box<dyn Error>> {
        let database = Connection::open_in_memory()?;
        database.execute_batch(CREATE_CODE_IDENTITIES)?;
        let stale_blob = "1111111111111111111111111111111111111111";
        let _ = database.execute(
            INSERT_CODE_IDENTITY,
            params![
                stale_blob,
                "earlier version",
                serde_json::to_string(&BlobCodeIdentity::NotUtf8)?,
            ],
        )?;
        let mut cache = FactCache::Open(FactStore::fixture(database)?);

        assert_eq!(
            cache.lookup_code_identity(stale_blob),
            CachedCodeIdentity::Missing
        );
        let identities = HashMap::from([
            (
                stale_blob.to_owned(),
                BlobCodeIdentity::Digest("code digest".to_owned()),
            ),
            (
                "2222222222222222222222222222222222222222".to_owned(),
                BlobCodeIdentity::UnreadableTokens,
            ),
            (
                "3333333333333333333333333333333333333333".to_owned(),
                BlobCodeIdentity::NotUtf8,
            ),
        ]);
        cache.store_code_identities(&identities);
        for (blob, identity) in identities {
            assert_eq!(
                cache.lookup_code_identity(&blob),
                CachedCodeIdentity::Found(identity)
            );
        }
        Ok(())
    }
}
