//! Check the waiter before a direct Codex signal.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use anyhow::Error;
use anyhow::Result;
use rustix::fs;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::inotify;
use rustix::fs::inotify::CreateFlags;
use rustix::io::Errno;
use rustix::process;
use rustix::process::Flock;
use rustix::process::FlockType;

use super::codex;
use super::constants::WAITER_LOCK;
use super::mail;
use super::mail::Pause;
use crate::constants;
use crate::identity::Priority;
use crate::identity::StaffId;
use crate::mailbox::MAILBOXES_FOLDER;
use crate::routing::CodexAccount;

pub(crate) enum RecipientState {
    Live,
    LiveUnrecorded(Error),
    NotLive,
}

fn waiter(folder: &Path) -> Result<RecipientState> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let fd = match fs::open(folder.join(WAITER_LOCK), flags, Mode::empty()) {
        Err(Errno::NOENT) => return Ok(RecipientState::NotLive),
        result => result.context("open waiter.lock")?,
    };
    let query = Flock::from(FlockType::WriteLock);
    let holder = process::fcntl_getlk(&fd, &query).context("find mailbox waiter")?;
    Ok(if holder.is_some() {
        RecipientState::Live
    } else {
        RecipientState::NotLive
    })
}

pub(crate) fn notify(
    recipient: &StaffId,
    account: &CodexAccount<'_>,
    priority: Priority,
    due_ms: u64,
    seconds: u64,
) -> Result<RecipientState> {
    let root = constants::state_root()?;
    let id = recipient.to_string();
    let folder = root.join(MAILBOXES_FOLDER).join(&id);
    if matches!(waiter(&folder)?, RecipientState::Live) {
        return Ok(RecipientState::Live);
    }
    let CodexAccount::Ready { home, thread } = account else {
        return Ok(RecipientState::NotLive);
    };
    if priority == Priority::Routine {
        return Ok(RecipientState::NotLive);
    }
    let _guard = codex::lock(&root)?;
    if matches!(waiter(&folder)?, RecipientState::Live) {
        return Ok(RecipientState::Live);
    }
    let events = inotify::init(CreateFlags::CLOEXEC).context("start inotify")?;
    // The clock can move back while send waits for the lock.
    if mail::now() < Duration::from_millis(due_ms) {
        return Ok(RecipientState::NotLive);
    }
    let batch = mail::scan(&folder, &id, &events, &mut Pause::Inactive).context("scan mailbox")?;
    if batch.count > 0 {
        codex::signal(home, thread, batch.count, Duration::from_secs(seconds))?;
        if let Err(error) = batch.record(&folder) {
            return Ok(RecipientState::LiveUnrecorded(error));
        }
    }
    Ok(RecipientState::Live)
}
