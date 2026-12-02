//! Store immutable blob facts and derived summaries in the main repository's selection
//! database.

use std::env;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::thread;
use std::time::Instant;

use gix::ObjectId;
use rusqlite::Connection;
use rusqlite::ErrorCode;
use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use rusqlite::params;

use crate::cache_constants::FACT_DATABASE_NAME;
use crate::constants::BUSY_TIMEOUT;
use crate::constants::WAL_RETRY_INTERVAL;
use crate::facts::FactReading;
use crate::home_path;
use crate::home_path::HomePathError;
use crate::sqlite_read;
use crate::sqlite_read::DatabaseFiles;
use crate::sqlite_read::DatabaseReadMode;
use crate::state_directory::STATE_DIRECTORY;

pub(crate) struct FactStore {
    database:       Connection,
    reader_version: ReaderVersion,
    access:         FactStoreAccess,
    tables:         StoreTables,
}

/// Whether the database holds a table. An older cache lacks it.
#[derive(Clone, Copy)]
enum StoreTable {
    Present,
    Absent,
}

#[derive(Clone, Copy)]
struct StoreTables {
    facts:      StoreTable,
    membership: StoreTable,
    cells:      StoreTable,
    answers:    StoreTable,
}

impl StoreTables {
    const CREATED: Self = Self {
        facts:      StoreTable::Present,
        membership: StoreTable::Present,
        cells:      StoreTable::Present,
        answers:    StoreTable::Present,
    };

    fn read(database: &Connection) -> Result<Self, CacheFailure> {
        let state = |name: &str| -> Result<StoreTable, CacheFailure> {
            Ok(
                if database
                    .query_row(SELECT_TABLE, [name], |_| Ok(()))
                    .optional()?
                    .is_some()
                {
                    StoreTable::Present
                } else {
                    StoreTable::Absent
                },
            )
        };
        Ok(Self {
            facts:      state(FACT_TABLE)?,
            membership: state(MEMBERSHIP_TABLE)?,
            cells:      state(CELL_TABLE)?,
            answers:    state(ANSWER_TABLE)?,
        })
    }
}

/// A stored cell summary: the commit resolutions it read and the encoded summary.
pub(crate) struct StoredCells {
    pub(crate) commits: String,
    pub(crate) summary: Vec<u8>,
}

/// The storage state of one requested cell summary at the current program version.
pub(crate) enum CachedCells {
    Found(StoredCells),
    Missing,
    Unavailable,
}

/// One cell summary to store: the request shape it answers and its key.
pub(crate) struct CellRow<'a> {
    pub(crate) request: &'a str,
    pub(crate) key:     &'a str,
    pub(crate) commits: &'a str,
    pub(crate) summary: &'a [u8],
}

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

enum FactStoreAccess {
    Writable,
    QuietCache {
        path:  PathBuf,
        files: Box<DatabaseFiles>,
    },
}

impl FactStoreAccess {
    fn verify(&self) -> Result<(), CacheFailure> {
        if let Self::QuietCache { path, files } = self
            && DatabaseFiles::read(path)? != **files
        {
            return Err(CacheFailure::CacheChanged);
        }
        Ok(())
    }
}

// A reading is often hundreds of kilobytes, so the table keeps its rowid: a seek in the small
// unique index then reads one reading. A WITHOUT ROWID table compared whole overflowing
// readings at each step of a seek, about ten readings for each lookup.
const CREATE_FACTS: &str = "CREATE TABLE IF NOT EXISTS blob_readings (
    blob_id TEXT NOT NULL,
    reader_version TEXT NOT NULL,
    reading TEXT NOT NULL,
    UNIQUE (blob_id, reader_version)
)";
const FACT_TABLE: &str = "blob_readings";
// The WITHOUT ROWID table of earlier programs. The store is derived, so its rows are dropped.
const DROP_OLD_FACT_TABLE: &str = "DROP TABLE IF EXISTS blob_facts";
const SELECT_FACT: &str =
    "SELECT reading FROM blob_readings WHERE blob_id = ?1 AND reader_version = ?2";
const INSERT_FACT: &str =
    "INSERT OR IGNORE INTO blob_readings (blob_id, reader_version, reading) VALUES (?1, ?2, ?3)";
/// How many reader versions keep their blob facts. The installed program and one branch build
/// share the store, and each version stores a full set of facts.
const KEPT_READER_VERSIONS: i64 = 2;
const CREATE_READER_VERSIONS: &str = "CREATE TABLE IF NOT EXISTS reader_versions (
    reader_version TEXT PRIMARY KEY,
    last_use INTEGER NOT NULL
) WITHOUT ROWID";
const SELECT_READER_VERSION: &str = "SELECT 1 FROM reader_versions WHERE reader_version = ?1";
// A counter orders the uses, so a clock change cannot reorder them.
const RECORD_READER_USE: &str = "INSERT INTO reader_versions (reader_version, last_use) \
     VALUES (?1, (SELECT coalesce(max(last_use), 0) + 1 FROM reader_versions)) \
     ON CONFLICT (reader_version) DO UPDATE SET last_use = excluded.last_use";
const FORGET_OLD_READER_VERSIONS: &str = "DELETE FROM reader_versions WHERE reader_version NOT IN \
     (SELECT reader_version FROM reader_versions ORDER BY last_use DESC LIMIT ?1)";
// This also removes the facts of a version that the table does not hold.
const DELETE_OLD_FACTS: &str = "DELETE FROM blob_readings WHERE reader_version NOT IN \
     (SELECT reader_version FROM reader_versions)";
const CREATE_MEMBERSHIP: &str = "CREATE TABLE IF NOT EXISTS membership_summaries (
    summary_key TEXT NOT NULL,
    program_version TEXT NOT NULL,
    membership TEXT NOT NULL,
    PRIMARY KEY (summary_key, program_version)
) WITHOUT ROWID";
const MEMBERSHIP_TABLE: &str = "membership_summaries";
const SELECT_TABLE: &str = "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1";
const SELECT_MEMBERSHIP: &str = "SELECT membership FROM membership_summaries \
     WHERE summary_key = ?1 AND program_version = ?2";
// A stored membership is a function of its key, so a new row may replace a damaged one.
const INSERT_MEMBERSHIP: &str = "INSERT OR REPLACE INTO membership_summaries \
     (summary_key, program_version, membership) VALUES (?1, ?2, ?3)";
// One row for each request shape, so that a new key replaces the old row and the table stays
// small. A large summary goes to overflow pages, so the table keeps its rowid.
const CREATE_CELLS: &str = "CREATE TABLE IF NOT EXISTS cell_summaries (
    request TEXT PRIMARY KEY,
    program_version TEXT NOT NULL,
    summary_key TEXT NOT NULL,
    commits TEXT NOT NULL,
    summary BLOB NOT NULL
)";
const CELL_TABLE: &str = "cell_summaries";
const SELECT_CELLS: &str = "SELECT commits, summary FROM cell_summaries \
     WHERE request = ?1 AND program_version = ?2 AND summary_key = ?3";
const INSERT_CELLS: &str = "INSERT OR REPLACE INTO cell_summaries \
     (request, program_version, summary_key, commits, summary) VALUES (?1, ?2, ?3, ?4, ?5)";

// One row for each unit, so that a new answer replaces the old one and the table stays small.
const CREATE_ANSWERS: &str = "CREATE TABLE IF NOT EXISTS next_answers (
    unit TEXT PRIMARY KEY,
    program_version TEXT NOT NULL,
    answer_key TEXT NOT NULL,
    commits TEXT NOT NULL,
    reads TEXT NOT NULL,
    reply BLOB NOT NULL
)";
const ANSWER_TABLE: &str = "next_answers";
const SELECT_ANSWER: &str = "SELECT commits, reads, reply FROM next_answers \
     WHERE unit = ?1 AND program_version = ?2 AND answer_key = ?3";
const INSERT_ANSWER: &str = "INSERT OR REPLACE INTO next_answers \
     (unit, program_version, answer_key, commits, reads, reply) VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

/// The fingerprint of the source code that defines a fact row.
struct ReaderVersion(&'static str);

impl ReaderVersion {
    const CURRENT: Self = Self(env!("CARGO_STYLE_READER_VERSION"));
}

/// The fingerprint of every crate source; a derived summary is valid only for its program.
struct ProgramVersion(&'static str);

impl ProgramVersion {
    const CURRENT: Self = Self(env!("CARGO_STYLE_PROGRAM_VERSION"));
}

/// The cache connection or the first failure that prevents its use.
pub(crate) enum FactCache {
    Open(FactStore),
    Unavailable(CacheFailure),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CacheFailure {
    #[error("{0}")]
    Location(#[from] io::Error),
    #[error("{0}")]
    Database(#[from] rusqlite::Error),
    #[error("cannot encode or decode blob facts: {0}")]
    Facts(#[from] serde_json::Error),
    #[error("SQLite returned journal mode {0} when WAL was requested")]
    JournalMode(String),
    #[error("the fact cache has an active journal or changed during the read")]
    CacheChanged,
}

/// The storage state of one requested row at the current reader or program version.
pub(crate) enum CachedFact {
    Found(String),
    Missing,
    Unavailable,
}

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

impl FactCache {
    pub(crate) fn open(common_dir: &Path) -> Self {
        match FactStore::open(common_dir) {
            Ok(store) => Self::Open(store),
            Err(reason) => Self::Unavailable(reason),
        }
    }

    pub(crate) fn open_existing(common_dir: &Path) -> Self {
        match FactStore::open_existing(common_dir) {
            Ok(store) => Self::Open(store),
            Err(reason) => Self::Unavailable(reason),
        }
    }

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

    pub(crate) fn lookup_cells(&mut self, request: &str, key: &str) -> CachedCells {
        let Self::Open(store) = self else {
            return CachedCells::Unavailable;
        };
        match store.lookup_cells(request, key) {
            Ok(found) => found,
            Err(reason) => {
                *self = Self::Unavailable(reason);
                CachedCells::Unavailable
            },
        }
    }

    pub(crate) fn store_cells(&mut self, row: &CellRow<'_>) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert_cells(row)
        {
            *self = Self::Unavailable(reason);
        }
    }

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

    pub(crate) fn disable(&mut self, reason: CacheFailure) {
        if matches!(self, Self::Open(_)) {
            *self = Self::Unavailable(reason);
        }
    }

    pub(crate) fn store_batch(&mut self, rows: &[NewFactRow]) {
        if let Self::Open(store) = self
            && let Err(reason) = store.insert(rows)
        {
            *self = Self::Unavailable(reason);
        }
    }

    pub(crate) fn finish(self) {
        if let Self::Unavailable(reason) = self {
            eprintln!("cargo-style: fact cache unavailable: {reason}");
        }
    }
}

impl FactStore {
    fn open(common_dir: &Path) -> Result<Self, CacheFailure> {
        let path = database_path(common_dir)?;
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        let mut database = Connection::open(path)?;
        database.busy_timeout(BUSY_TIMEOUT)?;
        enable_wal(&database)?;
        database.execute_batch(DROP_OLD_FACT_TABLE)?;
        database.execute_batch(CREATE_FACTS)?;
        database.execute_batch(CREATE_MEMBERSHIP)?;
        database.execute_batch(CREATE_CELLS)?;
        database.execute_batch(CREATE_ANSWERS)?;
        record_reader_use(&mut database, ReaderVersion::CURRENT.0)?;
        Ok(Self {
            database,
            reader_version: ReaderVersion::CURRENT,
            access: FactStoreAccess::Writable,
            tables: StoreTables::CREATED,
        })
    }

    fn open_existing(common_dir: &Path) -> Result<Self, CacheFailure> {
        let path = database_path(common_dir)?.canonicalize()?;
        let files = DatabaseFiles::read(&path)?;
        if !files.is_quiet() {
            return Err(CacheFailure::CacheChanged);
        }
        let database = sqlite_read::open_read_only(&path, DatabaseReadMode::Immutable)?;
        let tables = StoreTables::read(&database)?;
        Ok(Self {
            database,
            reader_version: ReaderVersion::CURRENT,
            access: FactStoreAccess::QuietCache {
                path,
                files: Box::new(files),
            },
            tables,
        })
    }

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

    fn lookup_cells(&self, request: &str, key: &str) -> Result<CachedCells, CacheFailure> {
        if matches!(self.tables.cells, StoreTable::Absent) {
            return Ok(CachedCells::Missing);
        }
        self.access.verify()?;
        let stored = self
            .database
            .prepare_cached(SELECT_CELLS)?
            .query_row(params![request, ProgramVersion::CURRENT.0, key], |row| {
                Ok(StoredCells {
                    commits: row.get(0)?,
                    summary: row.get(1)?,
                })
            })
            .optional()?;
        self.access.verify()?;
        Ok(stored.map_or(CachedCells::Missing, CachedCells::Found))
    }

    fn insert_cells(&mut self, row: &CellRow<'_>) -> Result<(), CacheFailure> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = transaction.prepare_cached(INSERT_CELLS)?.execute(params![
            row.request,
            ProgramVersion::CURRENT.0,
            row.key,
            row.commits,
            row.summary
        ])?;
        transaction.commit()?;
        Ok(())
    }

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
fn record_reader_use(database: &mut Connection, version: &str) -> Result<(), CacheFailure> {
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

fn database_path(common_dir: &Path) -> io::Result<PathBuf> {
    let common_dir = common_dir.canonicalize()?;
    let main_repository = common_dir
        .parent()
        .ok_or_else(|| io::Error::other("the Git common directory has no parent"))?;
    let state = match env::var_os(STATE_DIRECTORY) {
        Some(path) => expand_home(path.as_ref())?,
        None => home_path::directory()?.join(".local/state/style"),
    };
    let directory = state.join(main_repository.file_name().unwrap_or_default());
    Ok(directory.join(FACT_DATABASE_NAME))
}

fn expand_home(path: &Path) -> io::Result<PathBuf> {
    home_path::expand(path).map_err(|error| match error {
        HomePathError::MissingHome(error) => error,
        HomePathError::InvalidUser(error) => io::Error::other(error),
        HomePathError::UnknownUser | HomePathError::UserLookup => io::Error::other(format!(
            "cannot expand the home directory in {STATE_DIRECTORY}"
        )),
    })
}

fn enable_wal(database: &Connection) -> Result<(), CacheFailure> {
    let start = Instant::now();
    loop {
        let mode: String = database.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        if mode == "wal" {
            return Ok(());
        }

        match database
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))
        {
            Ok(mode) if mode == "wal" => return Ok(()),
            Ok(mode) => return Err(CacheFailure::JournalMode(mode)),
            Err(error)
                if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && start.elapsed() < BUSY_TIMEOUT =>
            {
                // SQLite can skip the busy handler during the first transition to WAL.
                thread::sleep(WAL_RETRY_INTERVAL);
            },
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::error::Error;
    use std::path::Path;

    use cargo_berth_test_support::FixtureCommand;
    use cargo_berth_test_support::fixture_tempdir;
    use gix::ObjectId;
    use rusqlite::Connection;

    use super::CREATE_FACTS;
    use super::CacheFailure;
    use super::CachedFact;
    use super::FactStore;
    use super::FactStoreAccess;
    use super::NewFactRow;
    use super::ReaderVersion;
    use super::StoreTable;
    use super::StoreTables;
    use super::enable_wal;
    use super::expand_home;
    use super::record_reader_use;
    use crate::cache_constants::FACT_DATABASE_NAME;
    use crate::facts::FactReading;

    #[test]
    fn an_empty_home_expands_a_tilde_from_the_root() -> Result<(), Box<dyn Error>> {
        const EMPTY_HOME_PROBE: &str = "CARGO_STYLE_TEST_EMPTY_HOME";
        if env::var_os(EMPTY_HOME_PROBE).is_some() {
            assert_eq!(expand_home(Path::new("./~/cache"))?, Path::new("/cache"));
            return Ok(());
        }

        let output = FixtureCommand::new(env::current_exe()?)
            .args([
                "--exact",
                "fact_store::tests::an_empty_home_expands_a_tilde_from_the_root",
            ])
            .env(EMPTY_HOME_PROBE, "1")
            .env("HOME", "")
            .output()?;
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        Ok(())
    }

    #[test]
    fn both_writers_can_insert_the_same_keys_after_both_observe_misses()
    -> Result<(), Box<dyn Error>> {
        let directory = fixture_tempdir("cargo-style-duplicate-insert-");
        let path = directory.path().join(FACT_DATABASE_NAME);
        let open = || -> Result<FactStore, CacheFailure> {
            let database = Connection::open(&path)?;
            enable_wal(&database)?;
            database.execute_batch(CREATE_FACTS)?;
            Ok(FactStore {
                database,
                reader_version: ReaderVersion::CURRENT,
                access: FactStoreAccess::Writable,
                tables: StoreTables {
                    facts:      StoreTable::Present,
                    membership: StoreTable::Absent,
                    cells:      StoreTable::Absent,
                    answers:    StoreTable::Absent,
                },
            })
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
