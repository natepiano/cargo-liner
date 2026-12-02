//! Open, validate, and configure the selection database.

use std::env;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::thread;
use std::time::Instant;

use rusqlite::Connection;
use rusqlite::ErrorCode;
use rusqlite::OptionalExtension;

use super::blob_readings;
use super::blob_readings::ReaderVersion;
use super::follow_memos;
use crate::cache_constants::FACT_DATABASE_NAME;
use crate::constants::ANSWER_TABLE;
use crate::constants::BUSY_TIMEOUT;
use crate::constants::CELL_TABLE;
use crate::constants::CODE_IDENTITY_TABLE;
use crate::constants::CREATE_ANSWERS;
use crate::constants::CREATE_CELLS;
use crate::constants::CREATE_CODE_IDENTITIES;
use crate::constants::CREATE_FACTS;
use crate::constants::CREATE_HISTORIES;
use crate::constants::CREATE_MEMBERSHIP;
use crate::constants::DROP_OLD_FACT_TABLE;
use crate::constants::FACT_TABLE;
use crate::constants::HISTORY_TABLE;
use crate::constants::MEMBERSHIP_TABLE;
use crate::constants::SELECT_TABLE;
use crate::constants::WAL_RETRY_INTERVAL;
use crate::home_path;
use crate::home_path::HomePathError;
use crate::sqlite_read;
use crate::sqlite_read::DatabaseFiles;
use crate::sqlite_read::DatabaseReadMode;
use crate::state_directory::STATE_DIRECTORY;

pub(crate) struct FactStore {
    pub(super) database:       Connection,
    pub(super) reader_version: ReaderVersion,
    pub(super) access:         FactStoreAccess,
    pub(super) tables:         StoreTables,
}

/// Whether the database holds a table. An older cache lacks it.
#[derive(Clone, Copy)]
pub(super) enum StoreTable {
    Present,
    Absent,
}

#[derive(Clone, Copy)]
pub(super) struct StoreTables {
    pub(super) facts:      StoreTable,
    pub(super) membership: StoreTable,
    pub(super) cells:      StoreTable,
    pub(super) answers:    StoreTable,
    pub(super) memos:      StoreTable,
    pub(super) histories:  StoreTable,
    pub(super) identities: StoreTable,
}

impl StoreTables {
    const CREATED: Self = Self {
        facts:      StoreTable::Present,
        membership: StoreTable::Present,
        cells:      StoreTable::Present,
        answers:    StoreTable::Present,
        memos:      StoreTable::Present,
        histories:  StoreTable::Present,
        identities: StoreTable::Present,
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
            memos:      follow_memos::memo_schema(database)?,
            histories:  state(HISTORY_TABLE)?,
            identities: state(CODE_IDENTITY_TABLE)?,
        })
    }
}

pub(super) enum FactStoreAccess {
    Writable,
    QuietCache {
        path:  PathBuf,
        files: Box<DatabaseFiles>,
    },
}

impl FactStoreAccess {
    pub(super) fn verify(&self) -> Result<(), CacheFailure> {
        if let Self::QuietCache { path, files } = self
            && DatabaseFiles::read(path)? != **files
        {
            return Err(CacheFailure::CacheChanged);
        }
        Ok(())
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

    pub(crate) fn disable(&mut self, reason: CacheFailure) {
        if matches!(self, Self::Open(_)) {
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
        follow_memos::prepare_memos(&mut database)?;
        database.execute_batch(CREATE_HISTORIES)?;
        database.execute_batch(CREATE_CODE_IDENTITIES)?;
        blob_readings::record_reader_use(&mut database, ReaderVersion::CURRENT.0)?;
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
    #[cfg(test)]
    pub(super) fn fixture(database: Connection) -> Result<Self, CacheFailure> {
        Ok(Self {
            tables: StoreTables::read(&database)?,
            database,
            reader_version: ReaderVersion::CURRENT,
            access: FactStoreAccess::Writable,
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

pub(super) fn enable_wal(database: &Connection) -> Result<(), CacheFailure> {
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

    use super::expand_home;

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
                "fact_store::store::tests::an_empty_home_expands_a_tilde_from_the_root",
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
}
