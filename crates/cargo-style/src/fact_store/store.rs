//! Open, validate, and configure the selection database.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use rusqlite::Connection;
use rusqlite::ErrorCode;
use rusqlite::TransactionBehavior;
use rusqlite::params;
use tempfile::TempDir;

use super::follow_memos;
use crate::cache_constants::FACT_DATABASE_NAME;
use crate::constants::BUSY_TIMEOUT;
use crate::constants::CELL_TABLE;
use crate::constants::CODE_IDENTITY_TABLE;
use crate::constants::CREATE_CELLS;
use crate::constants::CREATE_CODE_IDENTITIES;
use crate::constants::CREATE_HISTORIES;
use crate::constants::CREATE_MEMBERSHIP;
use crate::constants::CREATE_OBSERVATIONS;
use crate::constants::DELETE_OBSERVATION;
use crate::constants::DROP_OLD_ANSWERS;
use crate::constants::HISTORY_TABLE;
use crate::constants::MEMBERSHIP_TABLE;
use crate::constants::SAVE_OBSERVATION;
use crate::constants::SELECT_OBSERVATIONS;
use crate::constants::SELECT_TABLES;
use crate::constants::WAL_RETRY_INTERVAL;
use crate::home_path;
use crate::home_path::HomePathError;
use crate::outside_reads::InputKey;
use crate::outside_reads::Observation;
use crate::sqlite_read;
use crate::sqlite_read::DatabaseFiles;
use crate::sqlite_read::DatabaseReadMode;
use crate::state_directory::STATE_DIRECTORY;

pub(crate) struct FactStore {
    pub(super) database: Connection,
    pub(super) tables:   StoreTables,
}

/// Whether the database holds a table. An older cache lacks it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StoreTable {
    Present,
    Absent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct StoreTables {
    pub(super) membership: StoreTable,
    pub(super) cells:      StoreTable,
    pub(super) memos:      StoreTable,
    old_answers:           StoreTable,
    pub(super) histories:  StoreTable,
    pub(super) identities: StoreTable,
}

impl StoreTables {
    const CREATED: Self = Self {
        membership:  StoreTable::Present,
        cells:       StoreTable::Present,
        memos:       StoreTable::Present,
        old_answers: StoreTable::Absent,
        histories:   StoreTable::Present,
        identities:  StoreTable::Present,
    };

    fn read(database: &Connection) -> Result<Self, CacheFailure> {
        let mut tables = Self {
            membership:  StoreTable::Absent,
            cells:       StoreTable::Absent,
            memos:       follow_memos::memo_schema(database)?,
            histories:   StoreTable::Absent,
            identities:  StoreTable::Absent,
            old_answers: StoreTable::Absent,
        };
        let mut statement = database.prepare(SELECT_TABLES)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            match row.get::<_, String>(0)?.as_str() {
                MEMBERSHIP_TABLE => tables.membership = StoreTable::Present,
                CELL_TABLE => tables.cells = StoreTable::Present,
                HISTORY_TABLE => tables.histories = StoreTable::Present,
                CODE_IDENTITY_TABLE => tables.identities = StoreTable::Present,
                "next_answers" => tables.old_answers = StoreTable::Present,
                _ => {},
            }
        }
        Ok(tables)
    }
}

pub(crate) struct FactReader {
    path:     PathBuf,
    snapshot: Option<Box<Snapshot>>,
}

struct Snapshot {
    store:      FactStore,
    files:      DatabaseFiles,
    _directory: Option<TempDir>,
}

impl Snapshot {
    fn open(path: &Path, files: DatabaseFiles) -> Result<Self, CacheFailure> {
        let result = Self::connect(path, &files);
        if !files.snapshot_valid(&DatabaseFiles::read(path)?) {
            return Err(CacheFailure::CacheChanged);
        }
        let (store, directory) = result?;
        Ok(Self {
            store,
            files,
            _directory: directory,
        })
    }

    fn connect(
        path: &Path,
        files: &DatabaseFiles,
    ) -> Result<(FactStore, Option<TempDir>), CacheFailure> {
        let (database, directory) = if files.is_quiet() {
            (
                sqlite_read::open_read_only(path, DatabaseReadMode::Immutable)?,
                None,
            )
        } else {
            let directory = tempfile::tempdir()?;
            let view = directory.path().join(FACT_DATABASE_NAME);
            // SQLite checks the private file mode when it opens the WAL.
            fs::File::create(&view)?;
            files.copy_wal(path, &view)?;
            #[cfg(test)]
            crate::outside_reads::WAL_COPIES.set(crate::outside_reads::WAL_COPIES.get() + 1);
            let database = sqlite_read::open_read_only(&view, DatabaseReadMode::PrivateWal(path))?;
            // Keep the WAL index in memory. SQLite can share an index by inode even across paths.
            database.execute_batch("PRAGMA locking_mode=EXCLUSIVE")?;
            (database, Some(directory))
        };
        database.execute_batch("BEGIN")?;
        let tables = StoreTables::read(&database)?;
        Ok((FactStore { database, tables }, directory))
    }
}

impl FactReader {
    fn read<T>(
        &mut self,
        lookup: impl Fn(&FactStore) -> Result<T, CacheFailure>,
    ) -> Result<T, CacheFailure> {
        for _ in 0..3 {
            let files = DatabaseFiles::read(&self.path)?;
            if files.has_rollback() {
                continue;
            }
            // A new lookup must see commits since the previous lookup.
            if self
                .snapshot
                .as_ref()
                .is_none_or(|view| view.files != files)
            {
                self.snapshot = None;
                match Snapshot::open(&self.path, files) {
                    Err(CacheFailure::CacheChanged) => continue,
                    Ok(view) => self.snapshot = Some(Box::new(view)),
                    Err(error) => return Err(error),
                }
            }
            if let Some(view) = &self.snapshot {
                // A checkpoint can replace main pages during the lookup.
                // Discard even a query error if the files changed.
                let result = lookup(&view.store);
                if view.files.snapshot_valid(&DatabaseFiles::read(&self.path)?) {
                    return result;
                }
                self.snapshot = None;
            }
        }
        Err(CacheFailure::CacheChanged)
    }
}

/// The fingerprint of every crate source; a derived summary is valid only for its program.
pub(super) struct ProgramVersion(pub(super) &'static str);

impl ProgramVersion {
    pub(super) const CURRENT: Self = Self(env!("CARGO_STYLE_PROGRAM_VERSION"));
}

/// The cache connection or the first failure that prevents its use.
pub(crate) enum FactCache {
    Open(FactStore),
    Reader(FactReader),
    Unavailable(CacheFailure),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CacheFailure {
    #[error("{0}")]
    Location(#[from] io::Error),
    #[error("{source}")]
    MissingStore { path: PathBuf, source: io::Error },
    #[error(transparent)]
    FollowSpool(#[from] super::FollowSpoolFailure),
    #[error("{0}")]
    Database(#[from] rusqlite::Error),
    #[error("cannot encode or decode a code identity: {0}")]
    CodeIdentity(#[from] serde_json::Error),
    #[error("SQLite returned journal mode {0} when WAL was requested")]
    JournalMode(String),
    #[error("the fact cache has an active journal or changed during the read")]
    CacheChanged,
}

/// The storage state of one requested row at the current program version.
pub(crate) enum CachedFact {
    Found(String),
    Missing,
    Unavailable,
}

impl FactCache {
    pub(crate) fn open(common_dir: &Path) -> Self {
        match FactStore::open(common_dir) {
            Ok(store) => Self::Open(store),
            Err(reason) => Self::Unavailable(reason),
        }
    }

    pub(crate) fn open_existing(common_dir: &Path) -> Self {
        let path = match database_path(common_dir) {
            Ok(path) => path,
            Err(error) => return Self::Unavailable(error.into()),
        };
        match path.canonicalize() {
            Ok(path) => Self::Reader(FactReader {
                path,
                snapshot: None,
            }),
            Err(source) if source.kind() == ErrorKind::NotFound => {
                Self::Unavailable(CacheFailure::MissingStore { path, source })
            },
            Err(error) => Self::Unavailable(error.into()),
        }
    }

    pub(super) fn lookup<T>(
        &mut self,
        unavailable: T,
        lookup: impl Fn(&FactStore) -> Result<T, CacheFailure>,
    ) -> T {
        let result = match self {
            Self::Open(store) => lookup(store),
            Self::Reader(reader) => reader.read(lookup),
            Self::Unavailable(_) => return unavailable,
        };
        match result {
            Ok(value) => value,
            // Another lookup can succeed after a busy writer finishes.
            Err(CacheFailure::CacheChanged) => unavailable,
            Err(reason) => {
                *self = Self::Unavailable(reason);
                unavailable
            },
        }
    }

    pub(crate) fn has_old_answers(&mut self) -> bool {
        self.lookup(false, |store| {
            Ok(matches!(store.tables.old_answers, StoreTable::Present))
        })
    }

    pub(crate) fn finish(self) {
        if let Self::Unavailable(reason) = self {
            eprintln!("cargo-style: fact cache unavailable: {reason}");
        }
    }
}

impl FactCache {
    // BlobReader supplies the common directory even before the first write.
    pub(crate) fn observation_path(&self) -> Option<PathBuf> {
        match self {
            Self::Reader(reader) => Some(reader.path.clone()),
            Self::Unavailable(CacheFailure::MissingStore { path, .. }) => Some(path.clone()),
            Self::Unavailable(_) => None,
            Self::Open(store) => store.database.path().map(PathBuf::from),
        }
    }

    pub(crate) fn observations(&mut self, scope: &str) -> HashMap<InputKey, Observation> {
        self.lookup(HashMap::new(), |store| {
            let Ok(mut query) = store.database.prepare(SELECT_OBSERVATIONS) else {
                // A store from before the first scan has no observation table.
                return Ok(HashMap::new());
            };
            let rows = query.query_map([scope, ProgramVersion::CURRENT.0], |row| {
                Ok((
                    InputKey {
                        kind: row.get(0)?,
                        path: row.get(1)?,
                    },
                    Observation {
                        stamp:  row.get(2)?,
                        digest: row.get(3)?,
                        value:  row.get(4)?,
                    },
                ))
            })?;
            Ok(rows.filter_map(Result::ok).collect())
        })
    }

    pub(crate) fn save_observations(
        path: &Path,
        scope: &str,
        updates: &HashMap<InputKey, Observation>,
        removed: &HashMap<InputKey, Observation>,
    ) {
        // A late writer can replace a newer row. The next stamp check then forces one more read.
        #[cfg(not(test))]
        let _ = FactStore::write_observations(path, scope, updates, removed);
        #[cfg(test)]
        {
            let result = FactStore::write_observations(path, scope, updates, removed);
            crate::outside_reads::SAVE_ERROR.set(result.err().map(|error| error.to_string()));
        }
    }
}

impl FactStore {
    fn write_observations(
        path: &Path,
        scope: &str,
        updates: &HashMap<InputKey, Observation>,
        removed: &HashMap<InputKey, Observation>,
    ) -> Result<(), CacheFailure> {
        #[cfg(test)]
        crate::outside_reads::SAVES.set(crate::outside_reads::SAVES.get() + 1);
        let mut database = Self::connect(path, Duration::ZERO)?;
        #[cfg(test)]
        assert_eq!(
            database.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))?,
            0
        );
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute_batch(CREATE_OBSERVATIONS)?;
        {
            let mut save = transaction.prepare(SAVE_OBSERVATION)?;
            let mut delete = transaction.prepare(DELETE_OBSERVATION)?;
            for (key, row) in updates {
                let _ = save.execute(params![
                    scope,
                    key.kind,
                    key.path,
                    row.stamp,
                    row.digest,
                    row.value,
                    ProgramVersion::CURRENT.0
                ])?;
            }
            for (key, row) in removed {
                let _ = delete.execute(params![scope, key.kind, key.path, row.digest])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

impl FactStore {
    fn open(common_dir: &Path) -> Result<Self, CacheFailure> {
        Self::open_path(&database_path(common_dir)?)
    }

    fn connect(path: &Path, timeout: Duration) -> Result<Connection, CacheFailure> {
        #[cfg(test)]
        crate::outside_reads::WRITERS.set(crate::outside_reads::WRITERS.get() + 1);
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        let database = Connection::open(path)?;
        // SQLite can silently open a read-only file. Starting WAL can then leave a read-only index.
        if database.is_readonly(rusqlite::MAIN_DB)? {
            return Err(io::Error::from(ErrorKind::PermissionDenied).into());
        }
        database.busy_timeout(timeout)?;
        // cargo-style can make these facts again, so most commits do not wait for the disk.
        // In WAL mode, NORMAL can lose the last commits at a power failure but keeps the file
        // sound.
        database.pragma_update(None, "synchronous", "NORMAL")?;
        enable_wal(&database, timeout)?;
        Ok(database)
    }

    fn open_path(path: &Path) -> Result<Self, CacheFailure> {
        let mut database = Self::connect(path, BUSY_TIMEOUT)?;
        let tables = StoreTables::read(&database)?;
        if tables != StoreTables::CREATED {
            let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute_batch(CREATE_MEMBERSHIP)?;
            transaction.execute_batch(CREATE_CELLS)?;
            transaction.execute_batch(DROP_OLD_ANSWERS)?;
            follow_memos::prepare_memos(&transaction)?;
            transaction.execute_batch(CREATE_HISTORIES)?;
            transaction.execute_batch(CREATE_CODE_IDENTITIES)?;
            transaction.commit()?;
        }
        Ok(Self {
            database,
            tables: StoreTables::CREATED,
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(database: Connection) -> Result<Self, CacheFailure> {
        Ok(Self {
            tables: StoreTables::read(&database)?,
            database,
        })
    }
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

pub(super) fn enable_wal(database: &Connection, timeout: Duration) -> Result<(), CacheFailure> {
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
                    && start.elapsed() < timeout =>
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
    use std::cell::Cell;
    use std::env;
    use std::error::Error;
    use std::path::Path;
    use std::process::Command;

    use rusqlite::Connection;

    use super::CachedFact;
    use super::FactCache;
    use super::FactReader;
    use super::FactStore;
    use super::expand_home;
    use crate::state_directory::STATE_DIRECTORY;
    use crate::test_process;

    const SYNCHRONOUS_NORMAL: i64 = 1;

    #[test]
    fn cache_survives_a_writer_commit() -> Result<(), Box<dyn Error>> {
        const PROBE: &str = "CARGO_STYLE_TEST_LIVE_WRITER";
        if let Some(directory) = env::var_os(PROBE) {
            let common = Path::new(&directory).join("repo/.git");
            std::fs::create_dir_all(&common)?;
            {
                let mut seed = FactCache::open(&common);
                seed.store_membership("key", "before");
            }
            let mut reader = FactCache::open_existing(&common);
            assert!(
                matches!(reader.lookup_membership("key"), CachedFact::Found(row) if row == "before")
            );
            let mut writer = FactCache::open(&common);
            writer.store_membership("key", "after");
            assert!(
                matches!(writer.lookup_membership("key"), CachedFact::Found(row) if row == "after")
            );
            assert!(
                matches!(reader.lookup_membership("key"), CachedFact::Found(row) if row == "after")
            );
            let shm = super::database_path(&common)?.with_extension("sqlite-shm");
            let marks = std::fs::read(&shm)?;
            let mut second = FactCache::open_existing(&common);
            assert!(
                matches!(second.lookup_membership("key"), CachedFact::Found(row) if row == "after")
            );
            assert_eq!(marks, std::fs::read(shm)?);
            drop(writer);
            assert!(
                matches!(reader.lookup_membership("key"), CachedFact::Found(row) if row == "after")
            );
            return Ok(());
        }

        let directory = test_process::private_directory("live-writer-");
        let output = test_process::output(
            Command::new(env::current_exe()?)
                .args([
                    "--exact",
                    "fact_store::store::tests::cache_survives_a_writer_commit",
                ])
                .env(PROBE, directory.path())
                .env(STATE_DIRECTORY, directory.path().join("state")),
        )?;
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        Ok(())
    }

    #[test]
    fn a_writer_does_not_wait_for_the_disk_at_each_commit() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("disk-waits-");
        let store = FactStore::open_path(&directory.path().join("facts.sqlite"))?;
        let synchronous: i64 = store
            .database
            .pragma_query_value(None, "synchronous", |row| row.get(0))?;
        assert_eq!(synchronous, SYNCHRONOUS_NORMAL);
        Ok(())
    }

    #[test]
    fn cache_hits_during_continuous_wal_appends() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("wal-appends-");
        let path = directory.path().join("facts.sqlite");
        let writer = Connection::open(&path)?;
        super::enable_wal(&writer, super::BUSY_TIMEOUT)?;
        writer.execute_batch(crate::constants::CREATE_MEMBERSHIP)?;
        let insert = crate::constants::INSERT_MEMBERSHIP;
        let version = super::ProgramVersion::CURRENT.0;
        let _ = writer.execute(insert, ["key", version, "stored"])?;
        let mut reader = FactReader {
            path,
            snapshot: None,
        };
        for index in 0..32 {
            let row = reader.read(|store| {
                // Commit during every attempt, including retries.
                let _ = writer.execute(insert, ["other", version, &index.to_string()])?;
                store
                    .database
                    .query_row(
                        crate::constants::SELECT_MEMBERSHIP,
                        ["key", version],
                        |row| row.get::<_, String>(0),
                    )
                    .map_err(Into::into)
            })?;
            assert_eq!(row, "stored");
        }
        Ok(())
    }

    #[test]
    fn retry_a_wal_restart_after_a_completed_checkpoint() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("wal-restart-");
        let path = directory.path().join("facts.sqlite");
        let writer = Connection::open(&path)?;
        super::enable_wal(&writer, super::BUSY_TIMEOUT)?;
        writer.execute_batch(
            "CREATE TABLE probe(value INTEGER);
             INSERT INTO probe VALUES(1);
             PRAGMA wal_checkpoint(TRUNCATE);
             UPDATE probe SET value=2;
             PRAGMA wal_checkpoint(RESTART);",
        )?;
        let mut reader = FactReader {
            path,
            snapshot: None,
        };
        let attempts = Cell::new(0);
        let value = reader.read(|store| {
            let value: i64 = store
                .database
                .query_row("SELECT value FROM probe", [], |row| row.get(0))?;
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                assert_eq!(value, 2);
                writer.execute_batch("UPDATE probe SET value=3")?;
            }
            Ok(value)
        })?;
        assert_eq!(value, 3);
        assert_eq!(attempts.get(), 2);
        Ok(())
    }

    #[test]
    fn retry_a_checkpoint_during_lookup() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("checkpoint-lookup-");
        let path = directory.path().join("test + facts.sqlite");
        let writer = Connection::open(&path)?;
        super::enable_wal(&writer, super::BUSY_TIMEOUT)?;
        writer.execute_batch(
            "CREATE TABLE probe(value INTEGER);
             INSERT INTO probe VALUES(1);
             PRAGMA wal_checkpoint(TRUNCATE);
             UPDATE probe SET value=2;",
        )?;
        let mut reader = FactReader {
            path,
            snapshot: None,
        };
        let attempts = Cell::new(0);
        let pair = reader.read(|store| {
            let value = || {
                store
                    .database
                    .query_row("SELECT value FROM probe", [], |row| row.get::<_, i64>(0))
            };
            let first = value()?;
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                assert_eq!(first, 2);
                writer.execute_batch("UPDATE probe SET value=3")?;
                let busy: i64 =
                    writer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
                assert_eq!(busy, 0);
            }
            Ok((first, value()?))
        })?;
        assert_eq!(pair, (3, 3));
        assert_eq!(attempts.get(), 2);
        Ok(())
    }

    #[test]
    fn an_empty_home_expands_a_tilde_from_the_root() -> Result<(), Box<dyn Error>> {
        const EMPTY_HOME_PROBE: &str = "CARGO_STYLE_TEST_EMPTY_HOME";
        if env::var_os(EMPTY_HOME_PROBE).is_some() {
            assert_eq!(expand_home(Path::new("./~/cache"))?, Path::new("/cache"));
            return Ok(());
        }

        let output = test_process::output(
            Command::new(env::current_exe()?)
                .args([
                    "--exact",
                    "fact_store::store::tests::an_empty_home_expands_a_tilde_from_the_root",
                ])
                .env(EMPTY_HOME_PROBE, "1")
                .env("HOME", ""),
        )?;
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        Ok(())
    }
}
