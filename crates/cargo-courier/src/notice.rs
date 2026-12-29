//! One urgent message for a continuous settings fault.
use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::cli::output;
use crate::config;
use crate::config::Limits;
use crate::config::SettingFault;
use crate::constants;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::LockMode;
use crate::mailbox::Mailbox;
use crate::message::Sender;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::routing::Staff;

const DUTY: &str = "message-owner-notices";
const MARK: &str = "settings-notice";
const LIMITS: Limits = Limits {
    messages: 8,
    bytes:    262_144,
};

// A command with valid settings can remove the mark while another command waits for its lock.
fn locked_mark(path: &Path, mode: LockMode) -> io::Result<File> {
    loop {
        let file = mailbox::lock(path, mode)?;
        if outcome::at("inspect", path, file.metadata())?.nlink() != 0 {
            return Ok(file);
        }
    }
}

pub(crate) fn store(fault: &SettingFault) -> Result<(), Problem> {
    let root = constants::state_root().map_err(Problem::refuse)?;
    mailbox::folder(&root)?;
    let path = root.join(MARK);
    let mut mark = locked_mark(&path, LockMode::Create)?;
    if outcome::at("inspect", &path, mark.metadata())?.len() != 0 {
        return Ok(());
    }
    let duty = config::notice_duty().unwrap_or_else(|_| DUTY.to_owned());
    let staff = Staff::load()?;
    let holder = staff.duty(&duty)?;
    let message = StoredMessage {
        id:        MessageId::new(),
        from:      Sender::delivery_service(),
        to:        duty,
        recipient: holder.id.clone(),
        priority:  Priority::Urgent,
        body:      format!("Settings error: {fault}"),
        sent_at:   Timestamp::now(),
    };
    Mailbox::open(&holder.id)?.store(&message, message.sent_at.unix_millis(), LIMITS)?;
    let marked = outcome::at("write", &path, writeln!(mark, "{}", message.id));
    drop(mark);
    if let Err(error) = marked {
        output::error(format_args!("{}. {error}", Outcome::Saved.line(message.id)));
    }
    Ok(())
}

pub(crate) fn clear() -> Result<(), Problem> {
    let path = constants::state_root().map_err(Problem::refuse)?.join(MARK);
    match locked_mark(&path, LockMode::Existing) {
        Ok(mark) => {
            outcome::at("remove", &path, fs::remove_file(&path))?;
            drop(mark);
        },
        Err(error) if error.kind() == ErrorKind::NotFound => {},
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
