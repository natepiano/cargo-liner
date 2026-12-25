//! The stored failure of a `restore` for all mailboxes and the alert about it.

use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::constants::RESTORE_COMMAND;
use super::constants::RESTORE_FAILURE_FILE;
use super::notifier;
use super::notifier::NoticeError;
use super::notifier::Notifier;
use super::pass;
use super::repair::AlertState;
use super::repair::LastError;
use super::state_file::StateError;
use super::state_file::StateFile;
use super::state_file::StoredState;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::message::Timestamp;

/// The last failure of a `restore` for all mailboxes. The file is the only store of the alert about
/// it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RestoreFailure {
    /// The time of the first failure.
    opened: Timestamp,
    error:  LastError,
    alert:  AlertState,
}

fn failure_file(state_root: &Path) -> StateFile {
    StateFile::new(
        state_root,
        state_root.to_owned(),
        RESTORE_FAILURE_FILE.to_owned(),
    )
}

/// Stores the error `text` of a `restore` for all mailboxes that failed at `now`. The second
/// failure in sequence opens the alert. An alert that is open or sent stays as it is. After a
/// damaged file, the sequence begins again.
pub(super) fn record_failure(
    state_root: &Path,
    text: &str,
    now: Timestamp,
    settings: &Settings,
) -> Result<(), StateError> {
    let budget = &mut pass::attempt_budget(settings);
    let file = failure_file(state_root);
    let lock = file.lock(budget)?;
    let error = LastError::reported(text);
    let failure = match file.read::<RestoreFailure>(budget)? {
        StoredState::Absent | StoredState::Damaged(_) => RestoreFailure {
            opened: now,
            error,
            alert: AlertState::None,
        },
        StoredState::Present(RestoreFailure { opened, alert, .. }) => RestoreFailure {
            opened,
            error,
            alert: match alert {
                AlertState::None | AlertState::Open => AlertState::Open,
                AlertState::Sent => AlertState::Sent,
            },
        },
    };
    file.store(&lock, &failure)
}

/// The failures whose alert is open.
pub(super) fn open_failure(
    state_root: &Path,
    settings: &Settings,
) -> Result<Option<RestoreFailure>, StateError> {
    let stored = failure_file(state_root).read(&mut pass::attempt_budget(settings))?;
    Ok(match stored {
        StoredState::Present(
            failure @ RestoreFailure {
                alert: AlertState::Open,
                ..
            },
        ) => Some(failure),
        StoredState::Present(_) | StoredState::Absent | StoredState::Damaged(_) => None,
    })
}

/// Sends the open alert about the failures to the owner and marks it as sent. No lock is held
/// during that. After an error the alert stays open, and the next `restore` that fails sends it.
pub(super) fn send_failure_alert(
    state_root: &Path,
    notifier: &Notifier<'_>,
) -> Result<(), NoticeError> {
    let settings = notifier.settings;
    let Some(RestoreFailure { opened, error, .. }) = open_failure(state_root, settings)? else {
        return Ok(());
    };
    notifier.alert_owner(
        MessageId::of_notice(opened, RESTORE_COMMAND),
        notifier::restore_text(&error),
        &mut pass::attempt_budget(settings),
    )?;
    let budget = &mut pass::attempt_budget(settings);
    let file = failure_file(state_root);
    let lock = file.lock(budget)?;
    // A `restore` with no error can have ended the sequence, and a new one can be there.
    if let StoredState::Present(stored) = file.read::<RestoreFailure>(budget)?
        && stored.opened == opened
    {
        let alert = AlertState::Sent;
        file.store(&lock, &RestoreFailure { alert, ..stored })?;
    }
    Ok(())
}

/// Ends the sequence of failures after a `restore` for all mailboxes with no error.
pub(super) fn end_failure(state_root: &Path, settings: &Settings) -> Result<(), StateError> {
    failure_file(state_root).remove(&pass::attempt_budget(settings))
}
