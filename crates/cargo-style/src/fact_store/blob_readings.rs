//! Store parsed readings by blob and reader version.

use gix::ObjectId;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use rusqlite::params;

use super::store::CacheFailure;
use super::store::CachedFact;
use super::store::FactCache;
use super::store::FactStore;
use super::store::StoreTable;
use crate::constants::CREATE_READER_VERSIONS;
use crate::constants::DELETE_OLD_FACTS;
use crate::constants::FORGET_OLD_READER_VERSIONS;
use crate::constants::INSERT_FACT;
use crate::constants::KEPT_READER_VERSIONS;
use crate::constants::RECORD_READER_USE;
use crate::constants::SELECT_FACT;
use crate::constants::SELECT_READER_VERSION;
use crate::facts::FactReading;

/// A new fact row, encoded before the write transaction starts.
pub(crate) struct NewFactRow {
    blob:    ObjectId,
    reading: String,
}

impl NewFactRow {
    pub(crate) fn encode(blob: ObjectId, reading: &FactReading) -> Result<Self, CacheFailure> {
        Ok(Self {
            blob,
            reading: serde_json::to_string(reading)?,
        })
    }
}

/// The fingerprint of the source code that defines a fact row.
pub(super) struct ReaderVersion(pub(super) &'static str);

impl ReaderVersion {
    pub(super) const CURRENT: Self = Self(env!("CARGO_STYLE_READER_VERSION"));
}

impl FactCache {
    pub(crate) fn lookup(&mut self, blob: ObjectId) -> CachedFact {
        let Self::Open(store) = self else {
            return CachedFact::Unavailable;
        };
        match store.lookup(blob) {
            Ok(found) => found,
            Err(reason) => {
                *self = Self::Unavailable(reason);
                CachedFact::Unavailable
            },
        }
    }

    pub(crate) fn store_batch(&mut self, rows: &[NewFactRow]) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert(rows)
        {
            *self = Self::Unavailable(reason);
        }
    }
}

impl FactStore {
    fn lookup(&self, blob: ObjectId) -> Result<CachedFact, CacheFailure> {
        if matches!(self.tables.facts, StoreTable::Absent) {
            return Ok(CachedFact::Missing);
        }
        self.access.verify()?;
        let mut select = self.database.prepare_cached(SELECT_FACT)?;
        let reading = select
            .query_row(params![blob.to_string(), self.reader_version.0], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        self.access.verify()?;
        Ok(reading.map_or(CachedFact::Missing, CachedFact::Found))
    }

    fn insert(&mut self, rows: &[NewFactRow]) -> Result<(), CacheFailure> {
        if rows.is_empty() {
            return Ok(());
        }
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut insert = transaction.prepare_cached(INSERT_FACT)?;
            for row in rows {
                let _ = insert.execute(params![
                    row.blob.to_string(),
                    self.reader_version.0,
                    row.reading
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

/// Record a use of `version`. When the version is new to the store, keep the facts of only the
/// most recently used versions, so that each new program does not add a full set of facts.
pub(super) fn record_reader_use(
    database: &mut Connection,
    version: &str,
) -> Result<(), CacheFailure> {
    let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute_batch(CREATE_READER_VERSIONS)?;
    let known = transaction
        .query_row(SELECT_READER_VERSION, [version], |_| Ok(()))
        .optional()?
        .is_some();
    let _ = transaction.execute(RECORD_READER_USE, [version])?;
    if !known {
        let _ = transaction.execute(FORGET_OLD_READER_VERSIONS, [KEPT_READER_VERSIONS])?;
        let _ = transaction.execute(DELETE_OLD_FACTS, [])?;
    }
    transaction.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use cargo_berth_test_support::fixture_tempdir;
    use gix::ObjectId;
    use rusqlite::Connection;

    use super::CachedFact;
    use super::FactStore;
    use super::NewFactRow;
    use super::record_reader_use;
    use crate::cache_constants::FACT_DATABASE_NAME;
    use crate::constants::CREATE_FACTS;
    use crate::fact_store::store;
    use crate::fact_store::store::CacheFailure;
    use crate::facts::FactReading;

    #[test]
    fn both_writers_can_insert_the_same_keys_after_both_observe_misses()
    -> Result<(), Box<dyn Error>> {
        let directory = fixture_tempdir("cargo-style-duplicate-insert-");
        let path = directory.path().join(FACT_DATABASE_NAME);
        let open = || -> Result<FactStore, CacheFailure> {
            let database = Connection::open(&path)?;
            store::enable_wal(&database)?;
            database.execute_batch(CREATE_FACTS)?;
            FactStore::fixture(database)
        };
        let mut first = open()?;
        let mut second = open()?;
        let blobs = [
            ObjectId::from_hex(b"1111111111111111111111111111111111111111")?,
            ObjectId::from_hex(b"2222222222222222222222222222222222222222")?,
        ];
        let reading = FactReading::parse(b"fn sample() {}\n")?;
        let [first_row, second_row] = blobs.map(|blob| NewFactRow::encode(blob, &reading));
        let rows = [first_row?, second_row?];

        for row in &rows {
            assert!(matches!(first.lookup(row.blob)?, CachedFact::Missing));
            assert!(matches!(second.lookup(row.blob)?, CachedFact::Missing));
        }

        first.insert(&rows)?;
        let changes = second.database.total_changes();
        second.insert(&rows)?;
        assert_eq!(second.database.total_changes(), changes);

        for store in [&first, &second] {
            for row in &rows {
                assert!(matches!(
                    store.lookup(row.blob)?,
                    CachedFact::Found(reading) if reading == row.reading
                ));
            }
        }
        Ok(())
    }

    fn stored_versions(database: &Connection) -> Result<Vec<String>, rusqlite::Error> {
        database
            .prepare("SELECT DISTINCT reader_version FROM blob_readings ORDER BY reader_version")?
            .query_map([], |row| row.get(0))?
            .collect()
    }

    #[test]
    fn a_new_reader_version_keeps_the_facts_of_the_two_most_recent_versions()
    -> Result<(), Box<dyn Error>> {
        let mut database = Connection::open_in_memory()?;
        database.execute_batch(CREATE_FACTS)?;
        // Facts from before the version table existed belong to no recorded version.
        database.execute_batch(
            "INSERT INTO blob_readings VALUES ('blob', 'old', '{}'), ('blob', 'a', '{}'), \
                                           ('blob', 'b', '{}'), ('blob', 'c', '{}')",
        )?;

        record_reader_use(&mut database, "a")?;
        assert_eq!(stored_versions(&database)?, ["a"]);
        record_reader_use(&mut database, "a")?;
        database.execute_batch("INSERT INTO blob_readings VALUES ('blob', 'b', '{}')")?;
        record_reader_use(&mut database, "b")?;
        assert_eq!(stored_versions(&database)?, ["a", "b"]);

        // A known version only records its use, so "a" is now the most recent.
        record_reader_use(&mut database, "a")?;
        database.execute_batch("INSERT INTO blob_readings VALUES ('blob', 'c', '{}')")?;
        record_reader_use(&mut database, "c")?;
        assert_eq!(stored_versions(&database)?, ["a", "c"]);
        Ok(())
    }
}
