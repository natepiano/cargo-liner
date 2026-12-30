//! Wake the waiter with a new signal record after the quiet time takes effect.

use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::open;

use super::event;
use crate::constants;
use crate::constants::LOCK;
use crate::constants::NEW;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::LockMode;
use crate::mailbox::MAILBOXES_FOLDER;
use crate::mailbox::MailName;
use crate::mailbox::QUIET_UNTIL;
use crate::message::Timestamp;
use crate::outcome;
use crate::outcome::Problem;
use crate::wait::constants::PRIVATE_FILE_MODE;
use crate::wait::constants::SIGNALED;
use crate::wait::signals;
use crate::wait::signals::SignalState;

const TEMPORARY_QUIET: &str = ".quiet-until";
// The waiter uses .signaled without the mailbox lock.
const TEMPORARY_RESET: &str = ".hook-signaled";

#[derive(Clone, Copy)]
pub(super) enum QuietTime {
    Keep,
    Start(u64),
}

fn mailbox_path(id: &str) -> Result<PathBuf, Problem> {
    Ok(constants::state_root()
        .map_err(Problem::refuse)?
        .join(MAILBOXES_FOLDER)
        .join(id))
}

pub(super) fn stop(id: &str) -> Result<(), Problem> {
    let folder = mailbox_path(id)?;
    let new = folder.join(NEW);
    let path = folder.join(SIGNALED);
    // Most turns end without unread mail. Check only the names with one signal.
    for (name, state) in signals::records(&signals::read_state(&path)?) {
        if state == SignalState::Once && waiting(&new.join(name))? {
            let _guard = mailbox::lock(&folder.join(LOCK), LockMode::Create)?;
            return permit_second_signal(&folder, &new, &path);
        }
    }
    Ok(())
}

fn waiting(path: &Path) -> Result<bool, Problem> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        result => Ok(outcome::at("inspect mailbox entry", path, result)?.is_file()),
    }
}

fn permit_second_signal(folder: &Path, new: &Path, path: &Path) -> Result<(), Problem> {
    let mut text = String::new();
    let mut changed = false;
    for (name, state) in signals::records(&signals::read_state(path)?) {
        if !waiting(&new.join(name))? {
            continue;
        }
        if state == SignalState::Once {
            changed = true;
            SignalState::Again.append(name, &mut text);
        } else {
            state.append(name, &mut text);
        }
    }
    if changed {
        publish(folder, TEMPORARY_RESET, SIGNALED, &text)?;
    }
    Ok(())
}

pub(crate) fn reset_after_batch(id: &str, partial: bool) -> Result<(), Problem> {
    if partial {
        return reset(id, QuietTime::Keep);
    }
    // A pause holds routine mail. An urgent file can still wait after an archive error.
    let folder = mailbox_path(id)?;
    let _guard = mailbox::lock(&folder.join(LOCK), LockMode::Create)?;
    let records = signals::read_state(&folder.join(SIGNALED))?;
    let mut urgent = String::new();
    let mut changed = false;
    for (name, state) in signals::records(&records) {
        if MailName::try_from(name).is_ok_and(|mail| mail.priority == Priority::Routine) {
            changed = true;
        } else {
            state.append(name, &mut urgent);
        }
    }
    if changed {
        publish(&folder, TEMPORARY_RESET, SIGNALED, &urgent)?;
    }
    Ok(())
}

pub(super) fn reset(id: &str, quiet: QuietTime) -> Result<(), Problem> {
    let folder = mailbox_path(id)?;
    mailbox::folder(&folder)?;
    let guard = mailbox::lock(&folder.join(LOCK), LockMode::Create)?;
    let deadline = match quiet {
        QuietTime::Keep => Ok(()),
        QuietTime::Start(delay_ms) => save_deadline(&folder, delay_ms),
    };
    let reset = publish(&folder, TEMPORARY_RESET, SIGNALED, "");
    drop(guard);
    if let Err(error) = deadline {
        event::report(&error);
    }
    reset
}

fn save_deadline(folder: &Path, delay_ms: u64) -> Result<(), Problem> {
    let until = Timestamp::now()
        .unix_millis()
        .checked_add(delay_ms)
        .ok_or_else(|| Problem::refuse("quiet time exceeds the mailbox clock"))?;
    publish(folder, TEMPORARY_QUIET, QUIET_UNTIL, &until.to_string())
}

fn publish(folder: &Path, temporary: &str, target: &str, text: &str) -> Result<(), Problem> {
    let flags =
        OFlags::WRONLY | OFlags::TRUNC | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let temporary = folder.join(temporary);
    let mode = Mode::from_raw_mode(PRIVATE_FILE_MODE);
    let file = open(&temporary, flags | OFlags::CREATE, mode);
    let file = outcome::at("open", &temporary, file.map_err(Into::into))?;
    outcome::at(
        "set mode of",
        &temporary,
        rustix::fs::fchmod(&file, mode).map_err(Into::into),
    )?;
    let written = File::from(file).write_all(text.as_bytes());
    outcome::at("write", &temporary, written)?;
    let target = folder.join(target);
    outcome::at("publish", &target, fs::rename(temporary, &target))?;
    Ok(())
}
