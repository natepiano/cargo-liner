//! Select due mail by name. Keep the names until the reader moves the mail.

use std::collections::HashSet;
use std::fs;
use std::fs::File;
use std::io;
use std::io::BufReader;
use std::io::ErrorKind;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use rustix::fs as unix_fs;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::inotify;
use rustix::io::Errno;
use serde::Deserialize;
use serde::de::IgnoredAny;

use super::constants::PRIVATE_FILE_MODE;
use super::constants::SIGNALED;
use super::constants::TEMPORARY;
use super::waiter;
use crate::constants;
use crate::constants::NEW;
use crate::identity::Priority;
use crate::mailbox::MailName;
use crate::mailbox::QuietPeriod;
use crate::outcome;
use crate::outcome::Problem;

#[derive(Deserialize)]
struct Staff {
    rows: Vec<Agent>,
}

#[derive(Deserialize)]
struct Agent {
    id:     String,
    paused: Option<IgnoredAny>,
}

pub(super) enum Pause {
    Inactive,
    Watching(i32),
}

impl Pause {
    fn holds(&mut self, events: &OwnedFd, id: &str, routine_due: bool) -> Result<bool, Problem> {
        if routine_due {
            let path = constants::staff_record().map_err(Problem::refuse)?;
            if matches!(self, Self::Inactive) && paused(&path, id) {
                let folder = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                *self = Self::Watching(waiter::watch(events, folder)?);
            }
            // Read again after the watch starts to cover a concurrent rename.
            if !matches!(self, Self::Inactive) && paused(&path, id) {
                return Ok(true);
            }
        }
        if let Self::Watching(descriptor) = *self {
            inotify::remove_watch(events, descriptor)
                .map_err(|error| outcome::failed("stop watching staff folder", error))?;
        }
        *self = Self::Inactive;
        Ok(false)
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Deadline {
    At(Duration),
    // An event-only wait sorts after every due time.
    OnChange,
}

pub(super) struct Batch {
    names:               String,
    pub(super) count:    usize,
    pub(super) deadline: Deadline,
}

impl Batch {
    pub(super) fn record(&self, folder: &Path) -> Result<(), Problem> {
        let temporary = folder.join(TEMPORARY);
        let written = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(PRIVATE_FILE_MODE)
            .custom_flags(OFlags::NOFOLLOW.bits().cast_signed())
            .open(&temporary)
            .and_then(|mut file| file.write_all(self.names.as_bytes()));
        outcome::at("save signaled names in", &temporary, written)?;
        let target = folder.join(SIGNALED);
        outcome::at(
            "publish signaled names in",
            &target,
            fs::rename(temporary, &target),
        )?;
        Ok(())
    }

    fn keep(&mut self, name: &str) {
        self.names.push_str(name);
        self.names.push('\n');
    }
}

fn paused(path: &Path, id: &str) -> bool {
    // Only an absent file permits routine mail after an open error.
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => return error.kind() != ErrorKind::NotFound,
    };
    // A damaged record holds routine mail until the next rename.
    let Ok(staff) = serde_json::from_reader::<_, Staff>(BufReader::new(file)) else {
        return true;
    };
    staff
        .rows
        .iter()
        .any(|row| row.id == id && row.paused.is_some())
}

pub(super) fn now() -> Duration {
    // A clock before the epoch cannot put a message past its due time.
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn read_state(path: &Path) -> Result<String, Problem> {
    // Closing another descriptor for waiter.lock would release the process lock.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = unix_fs::open(path, flags, Mode::empty()).map_err(io::Error::from);
    match file.and_then(|fd| io::read_to_string(File::from(fd))) {
        // A missing file or a symbolic link holds no prior signals.
        Err(error)
            if error.kind() == ErrorKind::NotFound
                || error.raw_os_error() == Some(Errno::LOOP.raw_os_error()) =>
        {
            Ok(String::new())
        },
        names => outcome::at("read signaled names from", path, names).map_err(Into::into),
    }
}

pub(super) fn scan(
    folder: &Path,
    id: &str,
    events: &OwnedFd,
    pause: &mut Pause,
) -> Result<Batch, Problem> {
    let previous = read_state(&folder.join(SIGNALED))?;
    let known: HashSet<_> = previous.lines().collect();
    // The hook writes the quiet time before the sender publishes later mail.
    let mut entries = Vec::new();
    let new = folder.join(NEW);
    for entry in outcome::at("list", &new, fs::read_dir(&new))? {
        let entry = outcome::at("list", &new, entry)?;
        match entry.file_type() {
            Ok(kind) if kind.is_file() => entries.push(entry.file_name()),
            Ok(_) => {},
            // The reader can move mail between the list and the type check.
            Err(error) if error.kind() == ErrorKind::NotFound => {},
            Err(error) => outcome::at("inspect mailbox entry", &entry.path(), Err(error))?,
        }
    }
    drop(new);
    let quiet = QuietPeriod::read(folder);
    let mut batch = Batch {
        names:    String::new(),
        count:    0,
        deadline: Deadline::OnChange,
    };
    let mut routine = Vec::new();
    let current = now();
    for entry in entries {
        // A non-text name cannot identify a message.
        let Ok(name) = entry.into_string() else {
            continue;
        };
        let Ok(mail) = MailName::try_from(name.as_str()) else {
            continue;
        };
        let due = Duration::from_millis(quiet.due(&mail));
        if known.contains(name.as_str()) {
            batch.keep(&name);
        } else if due > current {
            batch.deadline = batch.deadline.min(Deadline::At(due));
        } else {
            match mail.priority {
                Priority::Routine => routine.push(name),
                Priority::Urgent => {
                    batch.keep(&name);
                    batch.count += 1;
                },
            }
        }
    }
    match pause.holds(events, id, !routine.is_empty()) {
        Ok(false) => {
            batch.count += routine.len();
            for name in routine {
                batch.keep(&name);
            }
        },
        // A pause error must not block urgent mail. Leave routine mail for another scan.
        Err(error) if batch.count == 0 => return Err(error),
        Ok(true) | Err(_) => {},
    }
    Ok(batch)
}
