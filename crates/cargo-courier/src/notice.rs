//! Service notices for faults and unread mail.
use std::collections::BTreeSet;
use std::fs::File;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Seek;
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
use crate::mailbox::ArchiveDates;
use crate::mailbox::Delivery;
use crate::mailbox::LockMode;
use crate::mailbox::MailName;
use crate::mailbox::MailText;
use crate::mailbox::Mailbox;
use crate::mailbox::StoreResult;
use crate::message::Sender;
use crate::message::SenderIdentity;
use crate::message::SenderKind;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::phone_alert;
use crate::routing::AmbiguousAgent;
use crate::routing::Caller;
use crate::routing::Staff;
use crate::routing::StaffMatch;
use crate::routing::StaffRow;
use crate::send::RepeatPolicy;

#[cfg(target_os = "linux")]
const SIGNAL_MARK: &str = "signal-notice";
const DUTY: &str = "message-owner-notices";
const MARK: &str = "settings-notice";
pub(crate) const LIMITS: Limits = Limits {
    messages: 8,
    bytes:    262_144,
};

pub(crate) fn settings(fault: &SettingFault, caller: Result<impl Into<Caller>, Problem>) {
    if let Err(error) = store_settings(fault, caller.map(Into::into), true) {
        output::error(outcome::one_line(&format!(
            "cannot store the settings notice: {error}"
        )));
    }
}

pub(crate) fn store_settings(
    fault: &SettingFault,
    caller: Result<Caller, Problem>,
    report: bool,
) -> Result<(), Problem> {
    let root = constants::state_root().map_err(Problem::refuse)?;
    mailbox::folder(&root)?;
    let duty = fallback_duty();
    store(&root.join(MARK), report, || {
        let staff = Staff::load()?;
        let holder = staff.duty(&duty)?;
        let sender = caller.and_then(|caller| caller.sender(&staff, AmbiguousAgent::UseAddress));
        let from = sender.map_or_else(
            |_| Sender::delivery_service(),
            |sender| Sender::started_by(PROGRAM, sender),
        );
        Ok((
            service_mail(
                from,
                duty,
                holder.id.clone(),
                Priority::Urgent,
                format!("Settings error: {fault}"),
            ),
            LIMITS,
        ))
    })
}

fn fallback_duty() -> String { config::notice_duty().unwrap_or_else(|_| DUTY.to_owned()) }

pub(crate) fn clear_phone(staff: &Staff, settings: Result<&Settings, &SettingFault>) {
    phone_alert::clear_if(|| {
        let duty = settings.map_or_else(|_| fallback_duty(), |config| config.duty.clone());
        let Ok(holder) = staff.duty(&duty) else {
            return Ok(false);
        };
        let mailbox = Mailbox::for_status(holder.id.clone())?;
        let body = settings.map_or(config::MAX_BODY_BYTES, |config| config.body_bytes);
        mailbox.has_notice_room(body, |priority| {
            settings.map_or(LIMITS, |config| config.limits(priority))
        })
    });
}

pub(crate) fn undelivered(
    staff: &Staff,
    settings: Result<&Settings, &SettingFault>,
    from: Sender,
    priority: Priority,
    reason: &str,
    text: &MailText,
    repeat: RepeatPolicy,
) -> Result<String, Problem> {
    let duty = settings.map_or_else(|_| fallback_duty(), |config| config.duty.clone());
    let holder = staff.duty(&duty)?;
    let delay = if priority == Priority::Urgent || holder.is_worker() {
        0
    } else {
        settings.map_or_else(|_| holder.notice_delay(), |config| holder.delay_ms(config))
    };
    let mut message = service_mail(from, duty, holder.id.clone(), priority, reason.to_owned());
    let delivery = match repeat {
        RepeatPolicy::Standard if delay == 0 => Delivery::Immediate,
        RepeatPolicy::Standard => Delivery::Routine(delay),
        RepeatPolicy::Keyed(key, window) => {
            message.key = Some(key);
            let zone = settings.map_or(ArchiveDates::All, |config| {
                ArchiveDates::Local(&config.zone)
            });
            Delivery::Keyed {
                delay,
                window,
                zone,
            }
        },
    };
    let limits = settings.map_or(LIMITS, |config| config.limits(priority));
    let mailbox = Mailbox::open(&holder.id)?;
    let id = match mailbox.store_text(&mut message, delivery, limits, text)? {
        StoreResult::Saved(_) => {
            clear_phone(staff, settings);
            clear_full(&mailbox, priority);
            message.id
        },
        StoreResult::SameKey(id) => id,
        StoreResult::Full(limit) => return Err(Problem::Refused(limit)),
        StoreResult::Held => return Err(Problem::refuse("the notice was held")),
    };
    Ok(format!("the mail of {}: {id}", holder.name))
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
    store(&mailbox.full_mark(original.priority), true, || {
        Ok((
            service_mail(
                Sender::started_by(PROGRAM, original.from.clone()),
                settings.duty.clone(),
                holder.id.clone(),
                Priority::Urgent,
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
    store(&path, true, || {
        Ok((
            service_mail(
                Sender::delivery_service(),
                settings.duty.clone(),
                holder.id.clone(),
                Priority::Urgent,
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

fn service_mail(
    from: Sender,
    to: String,
    recipient: StaffId,
    priority: Priority,
    body: String,
) -> StoredMessage {
    StoredMessage {
        id: MessageId::new(),
        key: None,
        from,
        to,
        recipient,
        priority,
        body,
        sent_at: Timestamp::now(),
    }
}

fn store(
    path: &Path,
    report: bool,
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
    if !report {
        let _ = clear(&mailbox.full_mark(message.priority));
        return marked.map_err(Into::into);
    }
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

#[derive(Clone, Copy)]
pub(crate) enum UnreadMail<'a> {
    Saved(&'a StoredMessage),
    #[cfg(target_os = "linux")]
    AtStop(&'a Sender),
}

fn program_started_by_worker(sender: &Sender, worker: &StaffRow) -> bool {
    matches!(
        (&sender.identity, sender.kind()),
        (SenderIdentity::Session { native_id }, SenderKind::Program(_)) if worker.owns(native_id)
    )
}

pub(crate) fn unread(
    mailbox: &Mailbox,
    staff: &Staff,
    worker: &StaffRow,
    settings: &Settings,
    mail: UnreadMail<'_>,
) -> Result<(), Problem> {
    let _reader = mailbox.lock_reader()?;
    let names = mailbox.due(u64::MAX)?;
    if names.is_empty() {
        return Ok(());
    }
    let StaffMatch::Unique(director) = staff.director(worker)? else {
        return Err(Problem::Refused(format!("no director for {}", worker.name)));
    };
    let sender = match mail {
        UnreadMail::Saved(message) => {
            if program_started_by_worker(&message.from, worker)
                || matches!(&message.from.identity, SenderIdentity::Staff { staff_id, .. } if *staff_id == director.id)
            {
                return Ok(());
            }
            &message.from
        },
        #[cfg(target_os = "linux")]
        UnreadMail::AtStop(agent) => agent,
    };
    update_unread(mailbox, &names, |reported| {
        let mut result = Ok(());
        for name in &names {
            if reported.contains(&name.id) {
                continue;
            }
            let sent = match mail {
                UnreadMail::Saved(message) => {
                    if name.id != message.id {
                        continue;
                    }
                    report_unread(worker, director, settings, message, sender)
                },
                #[cfg(target_os = "linux")]
                UnreadMail::AtStop(_) => match mailbox.read(name) {
                    Ok(original) if program_started_by_worker(&original.from, worker) => continue,
                    Ok(original) => report_unread(worker, director, settings, &original, sender),
                    Err(error) => Err(error.into()),
                },
            };
            if sent.is_ok() {
                reported.insert(name.id);
            } else {
                result = result.and(sent);
            }
        }
        result
    })
}

fn read_reported(record: &mut File, path: &Path) -> Result<(String, BTreeSet<MessageId>), Problem> {
    let mut text = String::new();
    outcome::at("read", path, record.read_to_string(&mut text))?;
    let ids = text
        .lines()
        .filter_map(|id| MessageId::try_from(id).ok())
        .collect();
    Ok((text, ids))
}

#[cfg(target_os = "linux")]
pub(crate) fn reported(mailbox: &Mailbox) -> Result<BTreeSet<MessageId>, Problem> {
    let path = mailbox.unread_notices();
    match mailbox::lock(&path, LockMode::Existing) {
        Ok(mut record) => read_reported(&mut record, &path).map(|(_, ids)| ids),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn update_unread(
    mailbox: &Mailbox,
    names: &[MailName],
    send: impl FnOnce(&mut BTreeSet<MessageId>) -> Result<(), Problem>,
) -> Result<(), Problem> {
    let path = mailbox.unread_notices();
    let mut record = mailbox::lock(&path, LockMode::Create)?;
    let (text, mut reported) = read_reported(&mut record, &path)?;
    reported.retain(|id| names.iter().any(|name| name.id == *id));
    let result = send(&mut reported);
    let mut bytes = Vec::new();
    for id in reported {
        writeln!(bytes, "{id}")?;
    }
    if bytes != text.as_bytes() {
        outcome::at("rewind", &path, record.rewind())?;
        outcome::at("write", &path, record.write_all(&bytes))?;
        outcome::at("truncate", &path, record.set_len(bytes.len() as u64))?;
    }
    result
}

#[cfg(target_os = "linux")]
pub(crate) fn stalled(
    recipient: &StaffRow,
    sender: &StaffRow,
    settings: &Settings,
    original: &StoredMessage,
    caller: Sender,
) -> Result<(), Problem> {
    let priority = if sender.pause_holds_mail() {
        Priority::Routine
    } else {
        original.priority
    };
    let minutes = settings.stall_minutes;
    let unit = if minutes == 1 { "minute" } else { "minutes" };
    let message = service_mail(
        Sender::started_by(PROGRAM, caller),
        format!("{}{}", constants::STAFF_PREFIX, sender.id),
        sender.id.clone(),
        priority,
        format!(
            "{name} did not read your message {id} within {minutes} {unit} after the last signal. {name} is still running. The message still waits. You get this line only once.",
            name = recipient.name,
            id = original.id
        ),
    );
    let mailbox = Mailbox::open(&sender.id)?;
    let limits = settings.limits(priority);
    if !matches!(
        mailbox.store(&message, Delivery::Immediate, limits)?,
        StoreResult::Saved(_)
    ) {
        return Err(Problem::refuse("cannot save the unread notice"));
    }
    let _ = clear(&mailbox.full_mark(priority));
    Ok(())
}

fn report_unread(
    worker: &StaffRow,
    director: &StaffRow,
    settings: &Settings,
    original: &StoredMessage,
    caller: &Sender,
) -> Result<(), Problem> {
    let message = StoredMessage {
        id:        MessageId::new(),
        key:       None,
        from:      Sender::started_by(PROGRAM, caller.clone()),
        to:        format!("{}{}", constants::STAFF_PREFIX, director.id),
        recipient: director.id.clone(),
        priority:  original.priority,
        body:      format!(
            "{} is not in a turn. It did not read {} from {}. It gets this mail at the start of its next turn.",
            worker.name, original.id, original.from.name
        ),
        sent_at:   Timestamp::now(),
    };
    let mailbox = Mailbox::open(&director.id)?;
    let priority = original.priority;
    if let StoreResult::Full(limit) =
        mailbox.store(&message, Delivery::Immediate, settings.limits(priority))?
    {
        return Err(Problem::Refused(format!(
            "the {priority} mailbox for {} is full ({limit})",
            director.id
        )));
    }
    clear_full(&mailbox, priority);
    Ok(())
}
