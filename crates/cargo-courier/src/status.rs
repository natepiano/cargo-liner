use std::io;
use std::path::Path;

use jiff::civil::Date;

use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::cli::arguments::KEY;
use crate::cli::arguments::PROGRAM_OPTION;
use crate::cli::arguments::STATUS_OPTIONS;
use crate::cli::arguments::TO;
use crate::config::Settings;
use crate::constants;
use crate::constants::DAMAGED;
use crate::constants::NEW;
use crate::constants::READ;
use crate::identity::MessageId;
use crate::identity::StaffId;
use crate::mailbox;
use crate::mailbox::KeyMatch;
use crate::mailbox::MAILBOXES_FOLDER;
use crate::mailbox::MailFolder;
use crate::mailbox::MailName;
use crate::mailbox::Mailbox;
use crate::message::MessageKey;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::routing::AmbiguousAgent;
use crate::routing::Caller;
use crate::routing::ProgramName;
use crate::routing::Staff;

fn waiting(name: &MailName, settings: &Settings) -> (Outcome, String) {
    (
        Outcome::Waits,
        format!("{}, due {}", name.id, settings.zone.due(name.due)),
    )
}

fn archived(id: MessageId, date: Date) -> (Outcome, String) {
    (Outcome::Read, format!("{id}, {date}"))
}

pub(crate) fn by_key(args: &Arguments) -> Result<(Outcome, String), Problem> {
    let options = args.read(&STATUS_OPTIONS)?;
    options.no_words()?;
    let text = options.value(KEY)?.ok_or(ArgumentError::Required(KEY))?;
    let key = MessageKey::try_from(text.to_owned()).map_err(Problem::refuse)?;
    let caller = Caller::Program(ProgramName::try_from(options.required(PROGRAM_OPTION)?)?);
    let to = options.required(TO)?;
    let settings = Settings::load().map_err(Problem::refuse)?;
    let staff = Staff::load()?;
    let program = caller.sender(&staff, AmbiguousAgent::Refuse)?;
    let owner = staff.mailbox_owner(to, &settings, &caller)?;
    let mailbox = Mailbox::for_status(owner)?;
    Ok(match mailbox.newest(&program.name, &key)? {
        KeyMatch::NoMatch => (Outcome::Unknown, "no message with this key".to_owned()),
        KeyMatch::Found(name, MailFolder::New) => waiting(&name, &settings),
        KeyMatch::Found(name, MailFolder::Read(date)) => archived(name.id, date),
    })
}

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
            return Ok(waiting(&name, settings));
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
                return Ok(archived(id, date));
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
