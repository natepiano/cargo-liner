//! Choose the next command action from the result of the previous action.

use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::WriteError;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Request {
    Reopen {
        state: String,
        person_read: bool,
    },
    Merge(MergeOutcome),
    Released {
        pending: String,
        releases: Vec<Release>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MergeOutcome {
    Deferred(String),
    Saved,
}

#[derive(Deserialize)]
pub(super) struct Release {
    line: String,
    still_held: bool,
    holder_claim: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    RetryMerge(String),
    ReportFindings,
    Release,
    Wake,
    Released(String),
    HolderPending(String),
    RetryRelease(Vec<String>),
}

impl Request {
    pub(super) fn read(self, db: &Connection) -> Result<Value, WriteError> {
        match self {
            Self::Reopen { state, person_read } => {
                // The add already succeeded. Only a Git failure makes this check fatal.
                if state == "built" && !person_read {
                    Ok(json!({"RenameNotApplied": "hint", "GitReadFailed": "fail", "LedgerError": "omit"}))
                } else {
                    Ok(Value::Null)
                }
            },
            Self::Merge(MergeOutcome::Deferred(line)) => Ok(json!([Action::RetryMerge(line)])),
            Self::Merge(MergeOutcome::Saved) => Ok(json!([Action::ReportFindings, Action::Release])),
            Self::Released { pending, releases } => {
                // A release can change the set of waiters. Read it after all releases.
                let mut actions = Vec::new();
                if db.query_row("SELECT EXISTS(SELECT 1 FROM sync_waits)", [], |row| row.get::<_, bool>(0))? {
                    actions.push(Action::Wake);
                }
                if !pending.is_empty() && releases.iter().all(|release| release.line != pending) {
                    actions.push(Action::HolderPending(pending));
                }
                let mut retry = Vec::new();
                for release in releases {
                    if !release.still_held {
                        actions.push(Action::Released(release.line));
                    } else if release.holder_claim {
                        actions.push(Action::HolderPending(release.line));
                    } else {
                        retry.push(release.line);
                    }
                }
                if !retry.is_empty() {
                    actions.push(Action::RetryRelease(retry));
                }
                Ok(json!(actions))
            },
        }
    }
}
