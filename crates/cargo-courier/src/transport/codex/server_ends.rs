//! The failures of Codex servers since the last accepted message of each account.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Error;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use super::server_constants::CAUSE_BYTES;
use super::server_constants::EARLY_EXIT;
use super::server_constants::END_LIMIT;
use super::server_constants::END_ROWS;
use super::server_constants::ENDS;
use super::server_constants::ENDS_LOCK;
use super::server_constants::ENDS_TEMP;
use super::server_constants::HASH_DIGITS;
use super::server_constants::KEEP;
use super::server_constants::PRIVATE_MODE;
use super::server_constants::RECORD_LIMITS;
use super::server_constants::START_FAILED;
use super::server_constants::WRONG_LIMIT;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::config::Settings;
use crate::constants;
use crate::mailbox::durable;
use crate::mailbox::lock::LockedFile;
use crate::mailbox::record;
use crate::mailbox::record::RecordError;
use crate::message::Timestamp;
use crate::transport::RouteError;

/// The lock covers all accounts that share the user slice.
pub(super) struct ServerEnds {
    folder: PathBuf,
    rows:   Vec<Account>,
    guard:  LockedFile,
}

impl ServerEnds {
    pub(super) fn acquire(runtime: &Path, budget: &Budget) -> Result<LockedFile, RouteError> {
        LockedFile::acquire(runtime, ENDS_LOCK, budget.deadline.remaining()?)
            .map_err(|error| Error::other(error).into())
    }

    pub(super) fn lock(runtime: &Path, budget: &mut Budget) -> Result<Self, RouteError> {
        let guard = Self::acquire(runtime, budget)?;
        let folder = constants::state_root()?;
        durable::create_record_folder_below(&folder, &folder).map_err(Error::other)?;
        let mut rows = match record::read::<Vec<Account>>(&folder.join(ENDS), RECORD_LIMITS, budget)
        {
            Ok(rows) => rows,
            Err(
                RecordError::Missing
                | RecordError::Json(_)
                | RecordError::Read(ReadError::TooLarge),
            ) => Vec::new(),
            Err(RecordError::Read(error)) => return Err(error.into()),
            Err(error) => return Err(Error::other(error).into()),
        };
        let mut hashes = BTreeSet::new();
        if rows.len() > END_ROWS
            || rows
                .iter()
                .any(|row| row.validate().is_err() || !hashes.insert(&row.hash))
        {
            rows.clear();
        }
        let now = Timestamp::now();
        rows.retain(|row| matches!(row.newest(), Recency::At(time) if now.since(time) <= KEEP));
        Ok(Self {
            folder,
            rows,
            guard,
        })
    }

    pub(super) fn release(self) { drop(self.guard); }

    pub(super) fn open(&mut self, hash: &str, seconds: u64) -> Result<(), RouteError> {
        let start = Start::Open {
            time: Timestamp::now(),
            seconds,
        };
        if let Some(row) = self.rows.iter_mut().find(|row| row.hash == hash) {
            row.start = start;
        } else {
            self.rows.push(Account {
                hash: hash.to_owned(),
                start,
                ends: Ends::None,
            });
        }
        self.store()
    }

    /// Commit the end before the caller resets the failed unit.
    pub(super) fn settle(
        &mut self,
        hash: &str,
        observed: impl FnOnce() -> Result<ServerExit, RouteError>,
    ) -> Result<Settlement, RouteError> {
        let Some(row) = self.rows.iter_mut().find(|row| row.hash == hash) else {
            return Ok(Settlement::Unchanged);
        };
        let Start::Open { time, seconds } = row.start else {
            return Ok(Settlement::Unchanged);
        };
        let now = Timestamp::now();
        let (runtime, cause, peak) = match observed()? {
            ServerExit::Failed {
                runtime,
                cause,
                peak,
            } => (runtime, cause, peak),
            ServerExit::Absent => (now.since(time), EARLY_EXIT.to_owned(), Peak::Unknown),
            ServerExit::StartError => (Duration::ZERO, START_FAILED.to_owned(), Peak::Unknown),
            ServerExit::WrongLimit => (Duration::ZERO, WRONG_LIMIT.to_owned(), Peak::Unknown),
        };
        row.start = Start::Settled;
        let mut settlement = Settlement::Unchanged;
        if runtime < Duration::from_secs(seconds) {
            let count = match row.ends {
                Ends::None => 1,
                Ends::Last { count, .. } => count.saturating_add(1),
            };
            row.ends = Ends::Last {
                count,
                time: now,
                cause,
                peak,
            };
            if count == END_LIMIT {
                settlement = Settlement::Third;
            }
        }
        self.store()?;
        Ok(settlement)
    }

    pub(super) fn permit(
        &self,
        hash: &str,
        home: &Path,
        settings: &Settings,
        settlement: Settlement,
    ) -> Result<(), RouteError> {
        let Some(Account {
            ends:
                Ends::Last {
                    count,
                    time,
                    cause,
                    peak,
                },
            ..
        }) = self.rows.iter().find(|row| row.hash == hash)
        else {
            return Ok(());
        };
        let until = time.plus(settings.codex_servers.pause);
        if *count < END_LIMIT || Timestamp::now() >= until {
            return Ok(());
        }
        let until = until.to_second(&settings.zone);
        match settlement {
            Settlement::Unchanged => Err(RouteError::ServerPaused(until)),
            Settlement::Third => Err(RouteError::ThirdEnd {
                until,
                account: home.display().to_string(),
                cause: cause.clone(),
                peak: match peak {
                    Peak::Bytes(bytes) => format!("{bytes} bytes"),
                    Peak::Unknown => "unknown".to_owned(),
                },
            }),
        }
    }

    pub(super) fn accepted(
        runtime: &Path,
        hash: &str,
        budget: &mut Budget,
    ) -> Result<(), RouteError> {
        let mut server_ends = Self::lock(runtime, budget)?;
        if let Some(row) = server_ends.rows.iter_mut().find(|row| row.hash == hash)
            && matches!(row.ends, Ends::Last { .. })
        {
            row.ends = Ends::None;
            server_ends.store()?;
        }
        Ok(())
    }

    fn store(&mut self) -> Result<(), RouteError> {
        let now = Timestamp::now();
        self.rows
            .retain(|row| matches!(row.newest(), Recency::At(time) if now.since(time) <= KEEP));
        self.rows.sort_by_key(|row| Reverse(row.newest()));
        self.rows.truncate(END_ROWS);
        let bytes = serde_json::to_vec(&self.rows).map_err(Error::other)?;
        if bytes.len() > RECORD_LIMITS.bytes {
            return Err(RouteError::NoServer);
        }
        // Only the lock holder writes this file. A later write replaces an unfinished one.
        let temp = self.folder.join(ENDS_TEMP);
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(PRIVATE_MODE)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(temp, self.folder.join(ENDS))?;
        File::open(&self.folder)?.sync_all()?;
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Account {
    hash:  String,
    start: Start,
    ends:  Ends,
}

impl Account {
    fn validate(&self) -> Result<(), RouteError> {
        if self.hash.len() != HASH_DIGITS
            || !self.hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            || matches!(self.start, Start::Open { seconds: 0, .. })
            || matches!(self.ends, Ends::Last { count: 0, .. })
            || self.newest() == Recency::Empty
        {
            return Err(RouteError::NoServer);
        }
        if let Ends::Last { cause, .. } = &self.ends
            && (cause.is_empty()
                || cause.len() > CAUSE_BYTES
                || cause.chars().any(char::is_control))
        {
            return Err(RouteError::NoServer);
        }
        Ok(())
    }

    fn newest(&self) -> Recency {
        let start = match self.start {
            Start::Open { time, .. } => Recency::At(time),
            Start::Settled => Recency::Empty,
        };
        match self.ends {
            Ends::Last { time, .. } => start.max(Recency::At(time)),
            Ends::None => start,
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Recency {
    Empty,
    At(Timestamp),
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Start {
    Open { time: Timestamp, seconds: u64 },
    Settled,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Ends {
    None,
    Last {
        count: u32,
        time:  Timestamp,
        cause: String,
        peak:  Peak,
    },
}

pub(super) enum ServerExit {
    Absent,
    Failed {
        runtime: Duration,
        cause:   String,
        peak:    Peak,
    },
    StartError,
    WrongLimit,
}

#[derive(Clone, Copy)]
pub(super) enum Settlement {
    Unchanged,
    Third,
}

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(super) enum Peak {
    Unknown,
    #[serde(untagged)]
    Bytes(u64),
}

impl From<&str> for Peak {
    fn from(text: &str) -> Self {
        match text.parse() {
            Ok(bytes) if bytes != u64::MAX => Self::Bytes(bytes),
            _ => Self::Unknown,
        }
    }
}
