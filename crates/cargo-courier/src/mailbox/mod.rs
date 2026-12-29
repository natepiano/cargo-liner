mod durable;
mod lock;
mod name;

use std::fs;
use std::fs::DirEntry;
use std::fs::File;
use std::io;
use std::path::PathBuf;

pub(crate) use durable::folder;
pub(crate) use lock::LockMode;
pub(crate) use lock::lock;
pub(crate) use name::MailName;

use crate::cli::output;
use crate::config::Limits;
use crate::constants;
use crate::constants::LOCK;
use crate::constants::NEW;
use crate::constants::READ;
use crate::constants::TMP;
use crate::identity::StaffId;
use crate::message::StoredMessage;
use crate::outcome;
use crate::outcome::Problem;
use crate::support::regular_file;

pub(crate) const MAILBOXES_FOLDER: &str = "mailboxes";

pub(crate) struct Mailbox {
    root:  PathBuf,
    owner: StaffId,
}

impl Mailbox {
    pub(crate) fn open(owner: &StaffId) -> Result<Self, Problem> {
        let state = constants::state_root().map_err(Problem::refuse)?;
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

    fn files(&self, mut visit: impl FnMut(MailName, DirEntry) -> io::Result<()>) -> io::Result<()> {
        let path = self.root.join(NEW);
        for entry in outcome::at("list", &path, fs::read_dir(&path))? {
            let entry = outcome::at("list", &path, entry)?;
            if let Some(text) = entry.file_name().to_str()
                && let Ok(name) = MailName::try_from(text)
            {
                visit(name, entry)?;
            }
        }
        Ok(())
    }

    pub(crate) fn store(
        &self,
        message: &StoredMessage,
        due: u64,
        limits: Limits,
    ) -> Result<(), Problem> {
        if self.owner != message.recipient {
            return Err(Problem::refuse("wrong mailbox"));
        }
        let bytes = serde_json::to_vec(message).map_err(Problem::refuse)?;
        let _guard = lock(&self.root.join(LOCK), LockMode::Create)?;
        let mut total = bytes.len() as u64;
        let mut count = 0u64;
        self.files(|name, entry| {
            if name.priority != message.priority {
                return Ok(());
            }
            let info = outcome::at("inspect", &entry.path(), entry.metadata())?;
            if info.is_file() {
                total = total.saturating_add(info.len());
                count += 1;
            }
            Ok(())
        })?;
        if count >= limits.messages || total > limits.bytes {
            return Err(Problem::Refused(format!(
                "the {} mailbox for {} is full",
                message.priority, self.owner
            )));
        }
        let name = MailName {
            due,
            id: message.id,
            priority: message.priority,
        };
        durable::publish(&self.root, &name.to_string(), &bytes)?;
        Ok(())
    }

    pub(crate) fn due(&self, now: u64) -> io::Result<Vec<MailName>> {
        let guard = lock(&self.root.join(LOCK), LockMode::Create)?;
        let mut names = Vec::new();
        let mut errors = Vec::new();
        self.files(|name, entry| {
            if name.due <= now {
                match outcome::at("inspect", &entry.path(), entry.file_type()) {
                    Ok(kind) if kind.is_file() => names.push(name),
                    Ok(_) => {},
                    Err(error) => errors.push(error),
                }
            }
            Ok(())
        })?;
        drop(guard);
        errors.into_iter().for_each(output::error);
        Ok(names)
    }

    fn path(&self, name: &MailName) -> PathBuf { self.root.join(NEW).join(name.to_string()) }

    pub(crate) fn read(&self, name: &MailName) -> io::Result<StoredMessage> {
        let path = self.path(name);
        let file = regular_file::open(&path)?;
        let parsed = serde_json::from_reader(io::BufReader::new(file));
        let message: StoredMessage = outcome::at("read", &path, parsed.map_err(Into::into))?;
        let matches_name = message.id == name.id && message.priority == name.priority;
        if !matches_name || message.recipient != self.owner {
            let reason = io::Error::other("the message does not match its mailbox or file name");
            return outcome::at("read", &path, Err(reason));
        }
        Ok(message)
    }

    pub(crate) fn keep(&self, names: &[MailName], date: &str) -> io::Result<()> {
        if names.is_empty() {
            return Ok(());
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
        errors.into_iter().for_each(output::error);
        Ok(())
    }
}
