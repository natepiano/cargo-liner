//! Wake the waiter with a new signal record after the quiet time takes effect.

use std::fs;
use std::fs::File;
use std::io::Write;
use std::path::Path;

use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::open;

use super::event;
use crate::constants;
use crate::constants::LOCK;
use crate::mailbox;
use crate::mailbox::LockMode;
use crate::mailbox::MAILBOXES_FOLDER;
use crate::mailbox::QUIET_UNTIL;
use crate::message::Timestamp;
use crate::outcome;
use crate::outcome::Problem;
use crate::wait::constants::PRIVATE_FILE_MODE;
use crate::wait::constants::SIGNALED;

const TEMPORARY_QUIET: &str = ".quiet-until";
// The waiter uses .signaled without the mailbox lock.
const TEMPORARY_RESET: &str = ".hook-signaled";

#[derive(Clone, Copy)]
pub(super) enum QuietTime {
    Keep,
    Start(u64),
}

pub(super) fn reset(id: &str, quiet: QuietTime) -> Result<(), Problem> {
    let folder = constants::state_root()
        .map_err(Problem::refuse)?
        .join(MAILBOXES_FOLDER)
        .join(id);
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
