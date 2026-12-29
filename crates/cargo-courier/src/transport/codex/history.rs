//! The history records of a Codex thread and the search for its most recent file.

use std::fs;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Deserialize;
use uuid::Version;

use super::constants::ARCHIVE;
use super::constants::HISTORY_ENTRIES;
use super::constants::HISTORY_PREFIX;
use super::constants::HISTORY_SUFFIX;
use super::constants::SESSIONS;
use crate::budget::Budget;
use crate::identity;
use crate::transport::RouteError;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum HistoryRecord {
    EventMsg { payload: Event },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Event {
    TaskStarted {
        thread_id:        Option<String>,
        turn_id:          String,
        turn_attribution: Attribution,
    },
    ItemCompleted {
        thread_id: String,
        turn_id:   Option<String>,
        item:      Item,
    },
}

#[derive(Deserialize)]
pub(crate) struct Attribution {
    pub(crate) turn_trigger: TurnTrigger,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TurnTrigger {
    User,
    Queue,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
pub(crate) enum Item {
    UserMessage {
        client_id: String,
        content:   [Content; 1],
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Content {
    Text { text: String },
}

/// The server uses its local date. A change of time zone can put the file on either adjacent day.
pub(crate) fn history_file(
    home: &Path,
    thread: &str,
    budget: &Budget,
) -> Result<PathBuf, RouteError> {
    search(home, thread, budget, HISTORY_ENTRIES)
}

fn search(
    home: &Path,
    thread: &str,
    budget: &Budget,
    mut remaining: usize,
) -> Result<PathBuf, RouteError> {
    let (seconds, _) = identity::canonical_uuid(thread)
        .filter(|id| id.get_version() == Some(Version::SortRand))
        .and_then(|id| id.get_timestamp())
        .ok_or(RouteError::NoTranscript)?
        .to_unix();
    let seconds = i64::try_from(seconds).map_err(|_| RouteError::NoTranscript)?;
    let date = Timestamp::from_second(seconds)
        .map_err(|_| RouteError::NoTranscript)?
        .to_zoned(TimeZone::UTC)
        .date();
    let days = [Ok(date), date.yesterday(), date.tomorrow()];
    let archive = home.join(ARCHIVE);
    let mut folders = Vec::new();
    for day in days.into_iter().flatten() {
        let path = day.strftime("%Y/%m/%d").to_string();
        folders.push(home.join(SESSIONS).join(&path));
        folders.push(archive.join(path));
    }
    folders.push(archive);
    let suffix = format!("-{thread}{HISTORY_SUFFIX}");
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    for folder in folders {
        budget.deadline.remaining()?;
        let entries = match fs::read_dir(folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            remaining = remaining
                .checked_sub(1)
                .ok_or_else(|| Error::other("the history folders have too many entries"))?;
            let entry = entry?;
            let name = entry.file_name();
            if !name
                .as_encoded_bytes()
                .starts_with(HISTORY_PREFIX.as_bytes())
                || !name.as_encoded_bytes().ends_with(suffix.as_bytes())
            {
                continue;
            }
            let metadata = match entry.metadata() {
                // The server can move this file to the archive during the search.
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                metadata => metadata?,
            };
            if metadata.is_file() {
                let changed = metadata.modified()?;
                if newest.as_ref().is_none_or(|(time, _)| changed > *time) {
                    newest = Some((changed, entry.path()));
                }
            }
        }
    }
    newest.map(|(_, path)| path).ok_or(RouteError::NoTranscript)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::fs::File;
    use std::path::Path;
    use std::path::PathBuf;
    use std::time::SystemTime;

    use tempfile::TempDir;

    use super::RouteError;
    use crate::budget::tests;
    use crate::transport::codex::fixture::THREAD;

    fn history(home: &Path, folder: &str, thread: &str) -> PathBuf {
        let folder = home.join(folder);
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join(format!("rollout-time-{thread}.jsonl"));
        fs::write(&file, "").unwrap();
        file
    }

    #[test]
    fn a_thread_has_a_local_day_or_an_archive() {
        for folder in [
            "sessions/2026/12/24",
            "sessions/2026/12/25",
            "sessions/2026/12/26",
            "archived_sessions/2026/12/25",
            "archived_sessions",
        ] {
            let home = TempDir::new().unwrap();
            let expected = history(home.path(), folder, THREAD);
            assert_eq!(
                super::history_file(home.path(), THREAD, &tests::ample()).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn the_newest_history_wins_and_the_limit_covers_all_folders() {
        let home = TempDir::new().unwrap();
        let old = history(home.path(), "sessions/2026/12/25", THREAD);
        File::open(old)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        let new = history(home.path(), "archived_sessions", THREAD);
        assert_eq!(
            super::search(home.path(), THREAD, &tests::ample(), 2).unwrap(),
            new
        );
        assert!(matches!(
            super::search(home.path(), THREAD, &tests::ample(), 1),
            Err(RouteError::Read(_))
        ));
    }

    #[test]
    fn a_compressed_history_or_an_id_without_a_start_gives_no_route() {
        let home = TempDir::new().unwrap();
        let compressed = history(home.path(), "archived_sessions", THREAD);
        fs::rename(&compressed, compressed.with_extension("jsonl.zst")).unwrap();
        let other = "00000000-0000-4000-8000-000000000001";
        history(home.path(), "archived_sessions", other);
        for thread in [THREAD, other] {
            assert!(matches!(
                super::history_file(home.path(), thread, &tests::ample()),
                Err(RouteError::NoTranscript)
            ));
        }
    }
}
