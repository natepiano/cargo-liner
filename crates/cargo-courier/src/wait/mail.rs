//! Select due mail by name. Keep the names until the reader moves the mail.

use std::collections::HashSet;
use std::fs;
use std::fs::File;
use std::io::BufReader;
use std::io::ErrorKind;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use anyhow::Result;
use rustix::fs::inotify;
use serde::Deserialize;
use serde::de::IgnoredAny;

use super::constants::NEW;
use super::constants::QUIET_UNTIL;
use super::constants::SIGNALED;
use super::constants::TEMPORARY;
use super::waiter;
use crate::constants;
use crate::identity::Priority;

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
    fn holds(&mut self, events: &OwnedFd, id: &str, routine_due: bool) -> Result<bool> {
        if routine_due {
            let path = constants::staff_record()?;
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
            inotify::remove_watch(events, descriptor).context("stop watching staff folder")?;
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
    pub(super) fn record(&self, folder: &Path) -> Result<()> {
        let temporary = folder.join(TEMPORARY);
        File::create(&temporary)
            .and_then(|mut file| file.write_all(self.names.as_bytes()))
            .and_then(|()| fs::rename(temporary, folder.join(SIGNALED)))
            .context("save signaled names")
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

fn milliseconds(text: &str) -> Option<Duration> {
    // Ignore malformed names and quiet times.
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().map(Duration::from_millis)
}

pub(super) fn scan(folder: &Path, id: &str, events: &OwnedFd, pause: &mut Pause) -> Result<Batch> {
    let previous = match fs::read_to_string(folder.join(SIGNALED)) {
        Ok(names) => names,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let known: HashSet<_> = previous.lines().collect();
    // The hook writes the quiet time before the sender publishes later mail.
    let entries = fs::read_dir(folder.join(NEW))?
        .map(|entry| entry.map(|file| file.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    // An absent or unreadable quiet time imposes no delay.
    let quiet = fs::read_to_string(folder.join(QUIET_UNTIL))
        .ok()
        .and_then(|text| milliseconds(text.trim()))
        .unwrap_or_default();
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
        let mut parts = name.splitn(3, '-');
        let Some(due) = parts.next().and_then(milliseconds) else {
            continue;
        };
        let Ok(priority) = Priority::try_from(parts.next().unwrap_or_default()) else {
            continue;
        };
        if parts.next().is_none_or(str::is_empty) || name.contains(['\n', '\r']) {
            continue;
        }
        let due = if priority == Priority::Routine {
            due.max(quiet)
        } else {
            due
        };
        if known.contains(name.as_str()) {
            batch.keep(&name);
        } else if due > current {
            batch.deadline = batch.deadline.min(Deadline::At(due));
        } else {
            match priority {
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
