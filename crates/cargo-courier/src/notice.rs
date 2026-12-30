//! One notice for each continuous fault.
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;

use crate::cli::output;
use crate::config;
use crate::config::Limits;
use crate::config::SettingFault;
use crate::config::Settings;
use crate::constants;
use crate::constants::PROGRAM;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::identity::StaffId;
use crate::mailbox;
use crate::mailbox::Delivery;
use crate::mailbox::LockMode;
use crate::mailbox::Mailbox;
use crate::mailbox::StoreResult;
use crate::message::Sender;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::routing::AmbiguousAgent;
use crate::routing::Caller;
use crate::routing::Staff;

#[cfg(target_os = "linux")]
const SIGNAL_MARK: &str = "signal-notice";
const DUTY: &str = "message-owner-notices";
const MARK: &str = "settings-notice";
const LIMITS: Limits = Limits {
    messages: 8,
    bytes:    262_144,
};

pub(crate) fn settings(fault: &SettingFault, caller: Result<impl Into<Caller>, Problem>) {
    if let Err(error) = store_settings(fault, caller.map(Into::into)) {
        output::error(outcome::one_line(&format!(
            "cannot store the settings notice: {error}"
        )));
    }
}

fn store_settings(fault: &SettingFault, caller: Result<Caller, Problem>) -> Result<(), Problem> {
    let root = constants::state_root().map_err(Problem::refuse)?;
    mailbox::folder(&root)?;
    let duty = config::notice_duty().unwrap_or_else(|_| DUTY.to_owned());
    store(&root.join(MARK), || {
        let staff = Staff::load()?;
        let holder = staff.duty(&duty)?;
        let sender = caller.and_then(|caller| caller.sender(&staff, AmbiguousAgent::UseAddress));
        let from = sender.map_or_else(
            |_| Sender::delivery_service(),
            |sender| Sender::started_by(PROGRAM, sender),
        );
        Ok((
            urgent(
                from,
                duty,
                holder.id.clone(),
                format!("Settings error: {fault}"),
            ),
            LIMITS,
        ))
    })
}

pub(crate) fn full(
    mailbox: &Mailbox,
    staff: &Staff,
    settings: &Settings,
    original: &StoredMessage,
    detail: &str,
) -> Result<(), Problem> {
    let holder = staff.duty(&settings.duty)?;
    if holder.id == original.recipient {
        return Ok(());
    }
    store(&mailbox.full_mark(original.priority), || {
        Ok((
            urgent(
                Sender::started_by(PROGRAM, original.from.clone()),
                settings.duty.clone(),
                holder.id.clone(),
                detail.to_owned(),
            ),
            settings.limits(Priority::Urgent),
        ))
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn signal(folder: &Path, id: &str, name: &str, detail: &str) -> Result<(), Problem> {
    let path = folder.join(SIGNAL_MARK);
    // Skip both reads for a known fault. The store checks the mark under the lock.
    if path
        .symlink_metadata()
        .is_ok_and(|info| info.is_file() && info.len() != 0)
    {
        return Ok(());
    }
    let settings = Settings::load().map_err(Problem::refuse)?;
    let staff = Staff::load()?;
    let holder = staff.duty(&settings.duty)?;
    if holder.id.to_string() == id {
        return Ok(());
    }
    store(&path, || {
        Ok((
            urgent(
                Sender::delivery_service(),
                settings.duty.clone(),
                holder.id.clone(),
                outcome::one_line(&format!("cannot signal Codex agent {name}: {detail}")),
            ),
            settings.limits(Priority::Urgent),
        ))
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn clear_signal(folder: &Path) {
    if let Err(error) = clear(&folder.join(SIGNAL_MARK)) {
        output::error(format_args!("cannot clear the signal notice: {error}"));
    }
}

fn urgent(from: Sender, to: String, recipient: StaffId, body: String) -> StoredMessage {
    StoredMessage {
        id: MessageId::new(),
        from,
        to,
        recipient,
        priority: Priority::Urgent,
        body,
        sent_at: Timestamp::now(),
    }
}

fn store(
    path: &Path,
    make: impl FnOnce() -> Result<(StoredMessage, Limits), Problem>,
) -> Result<(), Problem> {
    let mut mark = mailbox::lock(path, LockMode::Create)?;
    if outcome::at("inspect", path, mark.metadata())?.len() != 0 {
        return Ok(());
    }
    let (message, limits) = make()?;
    let mailbox = Mailbox::open(&message.recipient)?;
    if let StoreResult::Full(limit) = mailbox.store(&message, Delivery::Immediate, limits)? {
        return Err(Problem::Refused(format!(
            "the urgent mailbox for {} is full ({limit})",
            message.recipient
        )));
    }
    let marked = outcome::at("write", path, writeln!(mark, "{}", message.id));
    drop(mark);
    clear_full(&mailbox, message.priority);
    if let Err(error) = marked {
        output::error(format_args!("{}. {error}", Outcome::Saved.line(message.id)));
    }
    Ok(())
}

pub(crate) fn clear_full(mailbox: &Mailbox, priority: Priority) {
    if let Err(error) = clear(&mailbox.full_mark(priority)) {
        output::error(format_args!(
            "cannot clear the full mailbox notice: {error}"
        ));
    }
}

pub(crate) fn clear_settings() -> Result<(), Problem> {
    clear(&constants::state_root().map_err(Problem::refuse)?.join(MARK))
}

fn clear(path: &Path) -> Result<(), Problem> {
    match mailbox::lock(path, LockMode::Existing) {
        Ok(mark) => {
            if outcome::at("inspect", path, mark.metadata())?.len() != 0 {
                outcome::at("empty", path, mark.set_len(0))?;
            }
        },
        Err(error) if error.kind() == ErrorKind::NotFound => {},
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
