use std::io;
use std::path::Path;

use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::DAMAGED;
use crate::constants::NEW;
use crate::constants::READ;
use crate::identity::MessageId;
use crate::identity::StaffId;
use crate::mailbox;
use crate::mailbox::MAILBOXES_FOLDER;
use crate::mailbox::MailName;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Problem;

fn find(path: &Path, id: MessageId) -> io::Result<Option<MailName>> {
    for item in mailbox::files(path)? {
        let (name, _) = item?;
        if name.id == id {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

pub(crate) fn run(args: &Arguments, settings: &Settings) -> Result<(Outcome, String), Problem> {
    let id = args.read(&[])?.message_id()?;
    let root = constants::state_root()
        .map_err(Problem::refuse)?
        .join(MAILBOXES_FOLDER);
    let mut boxes = Vec::new();
    for item in mailbox::entries(&root)? {
        let entry = item?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| StaffId::try_from(name).is_ok())
            && outcome::at("inspect", &entry.path(), entry.file_type())?.is_dir()
        {
            boxes.push(entry.path());
        }
    }
    for path in &boxes {
        if let Some(name) = find(&path.join(NEW), id)? {
            return Ok((
                Outcome::Waits,
                format!("{id}, due {}", settings.zone.due(name.due)),
            ));
        }
    }
    let oldest = settings
        .zone
        .date(id.millis())
        .yesterday()
        .map_err(Problem::refuse)?;
    for path in &boxes {
        for item in mailbox::entries(&path.join(READ))? {
            let entry = item?;
            if let Some(date) = mailbox::archive_date(&entry)
                && date >= oldest
                && outcome::at("inspect", &entry.path(), entry.file_type())?.is_dir()
                && find(&entry.path(), id)?.is_some()
            {
                return Ok((Outcome::Read, format!("{id}, {date}")));
            }
        }
    }
    for path in &boxes {
        if find(&path.join(DAMAGED), id)?.is_some() {
            return Ok((Outcome::Unknown, format!("{id}, damaged")));
        }
    }
    Ok((Outcome::Unknown, id.to_string()))
}
