//! Select due mail by name. Keep the names until the reader moves the mail.

use std::collections::HashMap;
use std::fs;
use std::fs::File;
use std::io::BufReader;
use std::io::ErrorKind;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use rustix::fs::OFlags;
use rustix::fs::inotify;
use serde::Deserialize;

use super::constants::PRIVATE_FILE_MODE;
use super::constants::SIGNALED;
use super::constants::TEMPORARY;
use super::signals;
use super::signals::SignalState;
use super::waiter;
use crate::constants;
use crate::constants::NEW;
use crate::identity::Priority;
use crate::mailbox::MailName;
use crate::mailbox::QuietPeriod;
use crate::outcome;
use crate::outcome::Problem;
use crate::routing::Pause;

#[derive(Deserialize)]
struct Staff {
    rows: Vec<Agent>,
}

#[derive(Deserialize)]
struct Agent {
    id:     String,
    #[serde(default)]
    paused: Pause,
}

pub(super) enum StaffWatch {
    Inactive,
    Watching(i32),
}

impl StaffWatch {
    pub(super) fn start(&mut self, events: &OwnedFd, path: &Path) -> Result<(), Problem> {
        if matches!(self, Self::Inactive) {
            let folder = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            *self = Self::Watching(waiter::watch(events, folder)?);
        }
        Ok(())
    }

    fn holds(&mut self, events: &OwnedFd, id: &str, routine_due: bool) -> Result<bool, Problem> {
        if !routine_due {
            return Ok(false);
        }
        let path = constants::staff_record().map_err(Problem::refuse)?;
        if matches!(self, Self::Inactive) {
            if !paused(&path, id) {
                return Ok(false);
            }
            self.start(events, &path)?;
        }
        // Read again after the watch starts to cover a concurrent rename.
        Ok(paused(&path, id))
    }

    fn stop(&mut self, events: &OwnedFd) -> Result<(), Problem> {
        if let Self::Watching(descriptor) = *self {
            inotify::remove_watch(events, descriptor)
                .map_err(|error| outcome::failed("stop watching staff folder", error))?;
        }
        *self = Self::Inactive;
        Ok(())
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

    fn keep(&mut self, name: &str, state: SignalState) { state.append(name, &mut self.names); }

    fn signal(&mut self, name: &str, state: SignalState) {
        self.keep(name, state.after_signal());
        self.count += 1;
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
        .any(|row| row.id == id && row.paused == Pause::Active)
}

pub(super) fn now() -> Duration {
    // A clock before the epoch cannot put a message past its due time.
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub(super) fn scan(
    folder: &Path,
    id: &str,
    events: &OwnedFd,
    staff: &mut StaffWatch,
) -> Result<Batch, Problem> {
    let previous = signals::read_state(&folder.join(SIGNALED))?;
    let known: HashMap<_, _> = signals::records(&previous).collect();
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
        let state = known.get(name.as_str()).copied().unwrap_or_default();
        if matches!(state, SignalState::Once | SignalState::Twice) {
            batch.keep(&name, state);
        } else if due > current {
            batch.keep(&name, state);
            batch.deadline = batch.deadline.min(Deadline::At(due));
        } else {
            match mail.priority {
                Priority::Routine => routine.push((name, state)),
                Priority::Urgent => batch.signal(&name, state),
            }
        }
    }
    let held = match staff.holds(events, id, !routine.is_empty()) {
        Ok(held) => held,
        // A pause error must not block urgent mail.
        Err(error) if batch.count == 0 => return Err(error),
        Err(_) => true,
    };
    for (name, state) in routine {
        if held {
            batch.keep(&name, state);
        } else {
            batch.signal(&name, state);
        }
    }
    // A due signal can still need the watch for a missing Codex account.
    if !held && batch.count == 0 {
        staff.stop(events)?;
    }
    Ok(batch)
}
