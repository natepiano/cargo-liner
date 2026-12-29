//! The small files of the wakes in the state root.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Error;

use super::constants::STATE_LIMITS;
use crate::budget::Budget;
use crate::budget::DeadlineError;
use crate::constants::HomeError;
use crate::mailbox;
use crate::mailbox::durable;
use crate::mailbox::durable::DurableError;
use crate::mailbox::lock::LockError;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::record;
use crate::mailbox::record::RecordError;

/// One small file in the state root. It holds a `RepairRequest`, a `RestorePosition` or a
/// `RestoreFailure`.
pub(super) struct StateFile {
    state_root: PathBuf,
    /// The state root or a folder below it.
    folder:     PathBuf,
    name:       String,
}

/// What a read of a file of the wakes gave.
#[derive(Debug)]
pub(super) enum StoredState<T> {
    Absent,
    /// The file exists, and its content gives no value.
    Damaged(RecordError),
    Present(T),
}

/// Why one of these files was not read or not changed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StateError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
    #[error("a file of the wakes cannot be read")]
    Record(#[from] RecordError),
    #[error("a file of the wakes has no JSON form")]
    Form(#[from] Error),
    #[error(transparent)]
    Durable(#[from] DurableError),
}

impl StateFile {
    pub(super) fn new(state_root: &Path, folder: PathBuf, name: String) -> Self {
        Self {
            state_root: state_root.to_owned(),
            folder,
            name,
        }
    }

    pub(super) fn path(&self) -> PathBuf { self.folder.join(&self.name) }

    /// Reads the file. An error of the system or of the budget says nothing about its content.
    pub(super) fn read<T: DeserializeOwned>(
        &self,
        budget: &mut Budget,
    ) -> Result<StoredState<T>, StateError> {
        match record::read(&self.path(), STATE_LIMITS, budget) {
            Ok(value) => Ok(StoredState::Present(value)),
            Err(RecordError::Missing) => Ok(StoredState::Absent),
            Err(error) if error.is_lost() => Ok(StoredState::Damaged(error)),
            Err(error) => Err(error.into()),
        }
    }

    /// Takes the lock for a change of the file. A link below the state root is an error.
    pub(super) fn lock(&self, budget: &Budget) -> Result<MailboxLock, StateError> {
        durable::create_record_folder_below(&self.state_root, &self.folder)?;
        Ok(MailboxLock::with_clock(
            &self.folder,
            budget.deadline.remaining()?,
            budget.deadline.clock,
        )?)
    }

    pub(super) fn store(
        &self,
        lock: &MailboxLock,
        value: &impl Serialize,
    ) -> Result<(), StateError> {
        Ok(durable::replace(
            lock,
            &self.name,
            &serde_json::to_vec(value)?,
        )?)
    }

    /// Removes the file, or the link in its place. When it is absent, this creates nothing.
    pub(super) fn remove(&self, budget: &Budget) -> Result<(), StateError> {
        let is_absent = |error: io::Error| {
            matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
        };
        if fs::symlink_metadata(self.path()).is_err_and(is_absent) {
            return Ok(());
        }
        Ok(mailbox::remove_record(&self.lock(budget)?, &self.name)?)
    }
}
