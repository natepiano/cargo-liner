mod constants;
mod durable;
mod listing;
mod lock;
mod name;
mod quiet;
mod repeat_guard;
mod repeat_key;
mod store;
mod text;
mod turn;

use std::fs::File;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use constants::MAIL_BYTES;
pub(crate) use constants::MAILBOXES_FOLDER;
pub(crate) use durable::folder;
pub(crate) use listing::archive_date;
pub(crate) use listing::entries;
pub(crate) use listing::files;
pub(crate) use lock::LockMode;
pub(crate) use lock::lock;
use name::KeyMark;
pub(crate) use name::MailName;
#[cfg(target_os = "linux")]
pub(crate) use quiet::QUIET_UNTIL;
pub(crate) use quiet::QuietPeriod;
pub(crate) use repeat_key::ArchiveDates;
pub(crate) use repeat_key::KeyMatch;
pub(crate) use repeat_key::KeyWindow;
pub(crate) use repeat_key::MailFolder;
pub(crate) use store::Delivery;
use store::MailError;
pub(crate) use store::StoreResult;
pub(crate) use text::MailText;

use crate::cli::output;
use crate::constants::DAMAGED;
use crate::constants::LOCK;
use crate::constants::NEW;
use crate::constants::READ;
use crate::constants::TMP;
use crate::constants::state_root;
use crate::identity::Priority;
use crate::identity::StaffId;
use crate::message::StoredMessage;
use crate::outcome;
use crate::outcome::Problem;
use crate::support::limited_read;
use crate::support::limited_read::ReadError;
use crate::support::regular_file;

pub(crate) struct Mailbox {
    root:  PathBuf,
    owner: StaffId,
}

impl Mailbox {
    #[cfg(target_os = "linux")]
    pub(crate) const fn owner(&self) -> &StaffId { &self.owner }

    #[cfg(target_os = "linux")]
    pub(crate) fn has_mail(owner: &StaffId) -> Result<bool, Problem> {
        let path = state_root()
            .map_err(Problem::refuse)?
            .join(MAILBOXES_FOLDER)
            .join(owner.to_string())
            .join(NEW);
        for item in files(&path)? {
            let (_, entry) = item?;
            if entry.file_type()?.is_file() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn archive_path(&self, date: &str, name: &MailName) -> PathBuf {
        self.root.join(READ).join(date).join(name.to_string())
    }

    pub(crate) fn full_mark(&self, priority: Priority) -> PathBuf {
        self.root.join(format!("full-notice-{priority}"))
    }

    pub(crate) fn for_status(owner: StaffId) -> Result<Self, Problem> {
        let root = state_root()
            .map_err(Problem::refuse)?
            .join(MAILBOXES_FOLDER)
            .join(owner.to_string());
        Ok(Self { root, owner })
    }

    pub(crate) fn open(owner: &StaffId) -> Result<Self, Problem> {
        let state = state_root().map_err(Problem::refuse)?;
        let boxes = state.join(MAILBOXES_FOLDER);
        let root = boxes.join(owner.to_string());
        for path in [&state, &boxes, &root] {
            folder(path)?;
        }
        for child in [NEW, TMP, READ] {
            folder(&root.join(child))?;
        }
        Ok(Self {
            root,
            owner: owner.clone(),
        })
    }

    // A slow output stream must not hold the lock that senders need.
    pub(crate) fn lock_reader(&self) -> io::Result<File> {
        let path = self.root.join(READ);
        let archive = outcome::at("open", &path, File::open(&path))?;
        outcome::at("lock", &path, archive.lock())?;
        Ok(archive)
    }

    pub(crate) fn due(&self, now: u64) -> io::Result<Vec<MailName>> {
        let guard = lock(&self.root.join(LOCK), LockMode::Create)?;
        let quiet = QuietPeriod::read(&self.root);
        let mut names = Vec::new();
        let mut errors = Vec::new();
        for item in files(&self.root.join(NEW))? {
            let (name, entry) = item?;
            if quiet.due(&name) <= now {
                match outcome::at("inspect", &entry.path(), entry.file_type()) {
                    Ok(kind) if kind.is_file() => names.push(name),
                    Ok(_) => {},
                    Err(error) => errors.push(error),
                }
            }
        }
        drop(guard);
        errors.into_iter().for_each(output::error);
        Ok(names)
    }

    fn path(&self, name: &MailName) -> PathBuf { self.root.join(NEW).join(name.to_string()) }

    fn load(&self, name: &MailName, path: &Path) -> Result<StoredMessage, MailError> {
        let file = regular_file::open(path)?;
        let oversized = || MailError::Damaged(format!("file exceeds {MAIL_BYTES} bytes"));
        if outcome::at("inspect", path, file.metadata())?.len() > MAIL_BYTES as u64 {
            return Err(oversized());
        }
        let bytes = limited_read::file(path, file, MAIL_BYTES).map_err(|error| match error {
            ReadError::Io(error) => MailError::System(error),
            ReadError::TooLarge => oversized(),
        })?;
        let message: StoredMessage = serde_json::from_slice(&bytes)
            .map_err(|error| MailError::Damaged(error.to_string()))?;
        let matches_name = message.id == name.id
            && message.priority == name.priority
            && KeyMark::for_message(&message) == Ok(name.mark);
        if !matches_name || message.recipient != self.owner {
            return Err(MailError::Damaged(
                "the message does not match its mailbox or file name".to_owned(),
            ));
        }
        Ok(message)
    }

    fn quarantine(&self, source: &Path, name: &MailName) -> io::Result<PathBuf> {
        let _guard = lock(&self.root.join(LOCK), LockMode::Create)?;
        let damaged = self.root.join(DAMAGED);
        folder(&damaged)?;
        let destination = damaged.join(name.to_string());
        durable::move_file(source, &destination)?;
        Ok(destination)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn inspect(&self, name: &MailName) -> io::Result<StoredMessage> {
        self.load(name, &self.path(name))
            .map_err(|error| match error {
                MailError::System(error) => error,
                MailError::Damaged(reason) => io::Error::other(reason),
            })
    }

    pub(crate) fn read(&self, name: &MailName) -> io::Result<StoredMessage> {
        let path = self.path(name);
        match self.load(name, &path) {
            Ok(message) => Ok(message),
            Err(MailError::System(error)) => Err(error),
            Err(MailError::Damaged(reason)) => {
                let detail = match self.quarantine(&path, name) {
                    Ok(destination) => {
                        format!("moved damaged mail to {}: {reason}", destination.display())
                    },
                    Err(error) => format!(
                        "damaged mail remains in {}: {reason}. {error}",
                        path.display()
                    ),
                };
                Err(io::Error::other(outcome::one_line(&detail)))
            },
        }
    }

    pub(crate) fn keep(&self, names: &[MailName], date: &str) -> io::Result<usize> {
        if names.is_empty() {
            return Ok(0);
        }
        let guard = lock(&self.root.join(LOCK), LockMode::Create)?;
        let archive = self.root.join(READ).join(date);
        folder(&archive)?;
        let mut errors = Vec::new();
        for name in names {
            if let Err(error) =
                durable::move_file(&self.path(name), &archive.join(name.to_string()))
            {
                errors.push(error);
            }
        }
        drop(guard);
        let moved = names.len() - errors.len();
        errors.into_iter().for_each(output::error);
        Ok(moved)
    }
}
