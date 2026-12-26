//! The log of the results. A line has only metadata, and no text of a message.
//!
//! No result depends on the log. An error gives one line on the error output and stops nothing.

use std::cmp::Reverse;
use std::fs;
use std::fs::DirBuilder;
use std::fs::OpenOptions;
use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use serde_json::Error;

use super::Mailbox;
use super::MailboxError;
use super::admission::AdmitRefusal;
use super::admission::AdmitRequest;
use super::admission::Admitted;
use super::claim::ClaimFacts;
use super::cleanup::CleanupStep;
use super::constants::LOCK_FILE;
use super::constants::LOG_FILE_NAME;
use super::constants::LOG_FILE_SUFFIX;
use super::constants::LOG_FOLDER;
use super::constants::LOG_LOCK_WAIT;
use super::constants::NO_FOLLOW;
use super::constants::PRIVATE_FILE_MODE;
use super::damaged::ItemPlace;
use super::delivery::Delivered;
use super::delivery::DeliveryContext;
use super::delivery::DeliveryError;
use super::durable;
use super::durable::DurableError;
use super::lock::LockError;
use super::lock::LockedFile;
use super::pending;
use super::pending::PendingError;
use super::record::RecordError;
use super::support;
use crate::config::Settings;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::identity::DeliveryId;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::message::Timestamp;

/// The step that gave the result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LogCommand {
    Admission,
    Check,
    Cleanup,
    Delivery,
    Recovery,
    Repair,
    Retry,
}

/// What the result is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(super) enum LogSubject {
    /// The whole mailbox.
    Mailbox,
    /// One message, with the bytes of its body or of its file.
    Message { message: MessageId, bytes: u64 },
    /// The messages that a delivery selected, with the bytes of their files. No claim has them.
    Selection {
        messages: Vec<MessageId>,
        bytes:    u64,
    },
    /// A claim that was not read yet.
    Claim { delivery: DeliveryId },
    /// The messages of a claim, with the bytes of their files.
    Delivery {
        delivery: DeliveryId,
        messages: Vec<MessageId>,
        bytes:    u64,
    },
}

impl LogSubject {
    /// The mail that a delivery of `mailbox` selected.
    pub(super) fn selection(mailbox: &Mailbox, messages: Vec<MessageId>) -> Self {
        Self::Selection {
            bytes: file_bytes(mailbox, &messages),
            messages,
        }
    }

    /// The mail of the claim `facts` of `mailbox`. A completed delivery removes the files, so the
    /// call is before the attempt.
    pub(super) fn claimed(mailbox: &Mailbox, facts: &ClaimFacts) -> Self {
        Self::Delivery {
            delivery: facts.delivery,
            messages: facts.messages.clone(),
            bytes:    file_bytes(mailbox, &facts.messages),
        }
    }

    /// The message `id` of `mailbox`, whose file gives no message.
    pub(super) fn lost(mailbox: &Mailbox, id: MessageId) -> Self {
        Self::Message {
            message: id,
            bytes:   file_bytes(mailbox, &[id]),
        }
    }
}

/// Why a published file gave no message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LossCause {
    Damaged,
    Missing,
    OtherMessage,
}

impl From<&PendingError> for LossCause {
    fn from(error: &PendingError) -> Self {
        match error {
            PendingError::Record(_, RecordError::Missing) => Self::Missing,
            PendingError::OtherMessage { .. } => Self::OtherMessage,
            _ => Self::Damaged,
        }
    }
}

/// The result in fixed words. The text of an error can quote a message or a path, so it is not
/// here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(super) enum LogOutcome {
    AlreadyStored,
    ClockSkew,
    Confirmed,
    /// Another process has the work or ended it.
    DoneElsewhere,
    Emptied,
    Expired,
    Failed,
    Finished,
    IdReused,
    InProgress,
    /// The route takes the mail later.
    Later,
    /// The published file gave no message.
    Lost {
        cause: LossCause,
        place: ItemPlace,
    },
    MailboxFull,
    /// The cleanup continues in the next call.
    More,
    /// No file of the claim gave a message.
    NoMessage,
    Postponed,
    ReceiptPageFull,
    Rejected,
    RepeatHeld,
    RouteRefused,
    SlotBusy,
    StaleGeneration,
    Stored,
    Submitted,
    Uncertain,
    Unsettled,
}

impl From<&Result<Admitted, AdmitRefusal>> for LogOutcome {
    fn from(result: &Result<Admitted, AdmitRefusal>) -> Self {
        match result {
            Ok(Admitted::Stored { .. }) => Self::Stored,
            Ok(Admitted::AlreadyStored(_)) => Self::AlreadyStored,
            Err(refusal) => match refusal {
                AdmitRefusal::RoutineFull | AdmitRefusal::UrgentReserveFull => Self::MailboxFull,
                AdmitRefusal::ReceiptPageFull => Self::ReceiptPageFull,
                AdmitRefusal::IdReused => Self::IdReused,
                AdmitRefusal::InProgress => Self::InProgress,
                AdmitRefusal::RepeatHeld { .. } => Self::RepeatHeld,
                AdmitRefusal::Expired => Self::Expired,
                AdmitRefusal::ClockSkew => Self::ClockSkew,
                AdmitRefusal::StaleGeneration => Self::StaleGeneration,
                AdmitRefusal::Unsettled => Self::Unsettled,
                AdmitRefusal::Inconsistent
                | AdmitRefusal::WakeFailed(_)
                | AdmitRefusal::Storage(_) => Self::Failed,
            },
        }
    }
}

impl From<&Result<CleanupStep, MailboxError>> for LogOutcome {
    fn from(result: &Result<CleanupStep, MailboxError>) -> Self {
        match result {
            Ok(CleanupStep::Done) => Self::Finished,
            Ok(CleanupStep::More) => Self::More,
            Ok(CleanupStep::Emptied) => Self::Emptied,
            Err(_) => Self::Failed,
        }
    }
}

impl From<&Result<Delivered, DeliveryError>> for LogOutcome {
    fn from(result: &Result<Delivered, DeliveryError>) -> Self {
        match result {
            Ok(Delivered::Confirmed | Delivered::ConfirmedOpen) => Self::Confirmed,
            Ok(Delivered::Submitted) => Self::Submitted,
            Ok(Delivered::Later(_)) => Self::Later,
            Ok(Delivered::Postponed) => Self::Postponed,
            Ok(Delivered::Rejected(_)) => Self::Rejected,
            Ok(Delivered::Lost) => Self::NoMessage,
            Ok(Delivered::Uncertain) => Self::Uncertain,
            Ok(Delivered::RouteRefused(_)) => Self::RouteRefused,
            Ok(Delivered::SlotBusy) => Self::SlotBusy,
            Err(error) if error.is_done_elsewhere() => Self::DoneElsewhere,
            Err(_) => Self::Failed,
        }
    }
}

/// Why the log was not changed.
#[derive(Debug, thiserror::Error)]
enum LogError {
    #[error("the lock of the log cannot be taken")]
    Lock(#[from] LockError),
    #[error("the log cannot be changed")]
    Io(#[from] io::Error),
    #[error("a log event has no JSON form")]
    Form(#[from] Error),
    #[error("a log file cannot be examined")]
    File(#[from] DurableError),
    #[error("`{0}` has the name of a log file and is no file")]
    OtherEntry(PathBuf),
}

/// The entries of the folder that have the name of a log file.
struct LogFiles {
    /// The numbers of the files. The current file has the number zero. A link counts as a file,
    /// because its move or its removal does not change its target.
    numbers: Vec<u64>,
    /// An entry of another kind, for example a folder. The log never moves or removes it.
    other:   Option<PathBuf>,
}

impl LogFiles {
    fn read(folder: &Path) -> io::Result<Self> {
        let mut numbers = Vec::new();
        let mut other = None;
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let Some(number) = entry.file_name().to_str().and_then(file_number) else {
                continue;
            };
            let file_type = entry.file_type()?;
            if file_type.is_file() || file_type.is_symlink() {
                numbers.push(number);
            } else {
                other = Some(entry.path());
            }
        }
        Ok(Self { numbers, other })
    }
}

/// One result. The file has one JSON line for it.
#[derive(Clone, Debug, Serialize)]
pub(super) struct LogEvent {
    pub(super) at:      Timestamp,
    pub(super) command: LogCommand,
    pub(super) mailbox: MailboxId,
    #[serde(flatten)]
    pub(super) subject: LogSubject,
    #[serde(flatten)]
    pub(super) outcome: LogOutcome,
}

/// Writes one line for `event` in the log of the state root `root`. This lock is the last one that
/// a process takes, so the caller can hold the lock of a mailbox.
pub(super) fn append(root: &Path, event: &LogEvent, settings: &Settings) {
    support::print_failure(change(root, |folder| append_line(folder, event, settings)));
}

/// Removes each log file whose last line is older than `courier.log.keep_days` at the time of
/// `event`, and then does the same as `append`. An error of the removal does not stop the line.
pub(super) fn expire_and_append(root: &Path, event: &LogEvent, settings: &Settings) {
    support::print_failure(change(root, |folder| {
        let removed = remove_expired(folder, event.at, settings);
        let appended = append_line(folder, event, settings);
        removed.and(appended)
    }));
}

/// Writes the line for the result of one admission below the state root `root`.
pub(super) fn append_admission(
    root: &Path,
    request: &AdmitRequest,
    result: &Result<Admitted, AdmitRefusal>,
    now: Timestamp,
    settings: &Settings,
) {
    let message = &request.message;
    let event = LogEvent {
        at:      now,
        command: LogCommand::Admission,
        mailbox: message.mailbox(),
        subject: LogSubject::Message {
            message: message.id,
            bytes:   message.body.len() as u64,
        },
        outcome: LogOutcome::from(result),
    };
    append(root, &event, settings);
}

/// Writes the line for one step of a delivery.
pub(super) fn append_delivery(
    context: &DeliveryContext<'_>,
    command: LogCommand,
    subject: LogSubject,
    result: &Result<Delivered, DeliveryError>,
) {
    let mailbox = context.mailbox;
    let event = LogEvent {
        at: context.now,
        command,
        mailbox: mailbox.id.clone(),
        subject,
        outcome: LogOutcome::from(result),
    };
    append(mailbox.state_root(), &event, context.settings);
}

/// Writes the line for one result of the `repair` command.
pub(crate) fn append_repair<E>(
    root: &Path,
    mailbox: &MailboxId,
    result: &Result<(), E>,
    now: Timestamp,
    settings: &Settings,
) {
    let event = LogEvent {
        at:      now,
        command: LogCommand::Repair,
        mailbox: mailbox.clone(),
        subject: LogSubject::Mailbox,
        outcome: result
            .as_ref()
            .map_or(LogOutcome::Failed, |()| LogOutcome::Finished),
    };
    append(root, &event, settings);
}

/// Does `work` in the folder of the log with the lock of the log. A link in the place of the folder
/// is an error, so no removal leaves the state root. The log can be lost after a stop of the
/// machine, so its folder and its files get no flush.
fn change(root: &Path, work: impl FnOnce(&Path) -> Result<(), LogError>) -> Result<(), LogError> {
    let folder = root.join(LOG_FOLDER);
    durable::require_folders(root, &folder)?;
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_FOLDER_MODE)
        .create(&folder)?;
    // A unit test can hold the log lock until this call returns.
    let wait = if cfg!(test) {
        Duration::ZERO
    } else {
        LOG_LOCK_WAIT
    };
    let lock = LockedFile::acquire(&folder, LOCK_FILE, wait)?;
    let changed = work(&folder);
    drop(lock);
    changed
}

/// Appends the line for `event` to the current file. An error of the move of the files does not
/// stop the line, and the current file then passes its limit.
fn append_line(folder: &Path, event: &LogEvent, settings: &Settings) -> Result<(), LogError> {
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    let current = folder.join(file_name(0));
    let stored = match fs::symlink_metadata(&current) {
        Err(error) if error.kind() == ErrorKind::NotFound => 0,
        metadata => metadata?.len(),
    };
    let moved = if stored > 0 && stored.saturating_add(line.len() as u64) > settings.log.file_bytes
    {
        move_files(folder, settings.log.files)
    } else {
        Ok(())
    };
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(PRIVATE_FILE_MODE)
        .custom_flags(NO_FOLLOW)
        .open(&current)?
        .write_all(&line)?;
    moved
}

fn remove_expired(folder: &Path, now: Timestamp, settings: &Settings) -> Result<(), LogError> {
    let LogFiles { numbers, other } = LogFiles::read(folder)?;
    for number in numbers {
        let file = folder.join(file_name(number));
        if durable::expiry(&file, settings.log.keep)?.is_some_and(|expires| expires <= now) {
            fs::remove_file(&file)?;
        }
    }
    other.map_or(Ok(()), |entry| Err(LogError::OtherEntry(entry)))
}

/// Gives each file the next higher number, so the current file is absent after this. A file whose
/// new number is not below `files` is removed. An entry that has the name of a log file and is no
/// file is an error, and then nothing changes.
fn move_files(folder: &Path, files: u64) -> Result<(), LogError> {
    let LogFiles { mut numbers, other } = LogFiles::read(folder)?;
    if let Some(entry) = other {
        return Err(LogError::OtherEntry(entry));
    }
    numbers.sort_unstable_by_key(|number| Reverse(*number));
    for number in numbers {
        let file = folder.join(file_name(number));
        let next = number.saturating_add(1);
        if next < files {
            fs::rename(file, folder.join(file_name(next)))?;
        } else {
            fs::remove_file(file)?;
        }
    }
    Ok(())
}

/// The name of the log file that moved `number` times.
pub(super) fn file_name(number: u64) -> String {
    match number {
        0 => format!("{LOG_FILE_NAME}{LOG_FILE_SUFFIX}"),
        number => format!("{LOG_FILE_NAME}.{number}{LOG_FILE_SUFFIX}"),
    }
}

fn file_number(name: &str) -> Option<u64> {
    let number = name
        .strip_prefix(LOG_FILE_NAME)?
        .strip_suffix(LOG_FILE_SUFFIX)?;
    let number = match number.strip_prefix('.') {
        Some(number) => number.parse().ok()?,
        None => 0,
    };
    // Another text can have the same number, for example `01`.
    (file_name(number) == name).then_some(number)
}

/// The bytes of the files of `messages` in `pending/`. An absent file has none.
fn file_bytes(mailbox: &Mailbox, messages: &[MessageId]) -> u64 {
    messages
        .iter()
        .filter_map(|id| fs::symlink_metadata(pending::path(&mailbox.folder, *id)).ok())
        .map(|metadata| metadata.len())
        .sum()
}
