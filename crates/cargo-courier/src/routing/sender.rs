//! The original sender of a message.

use std::env;
use std::fs::File;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process;

use serde::Deserialize;

use super::constants::CODEX_THREAD;
use super::constants::PARENT_STEPS;
use super::constants::SESSION_LIMITS;
use super::staff_index;
use super::staff_index::IndexKey;
use super::staff_row::StaffRow;
use crate::bounded;
use crate::bounded::json_shape;
use crate::budget::Budget;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::constants::STAFF_PREFIX;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::message::ReplyRoute;
use crate::message::Sender;
use crate::message::SenderIdentity;
use crate::message::UnavailableReason;
use crate::process as system_process;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::process::ProcessStart;

/// The sender name that the recipient sees.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SenderName {
    /// The record of the sender gives the name.
    FromRecord,
    Given(String),
}

/// The original sender with the facts that a stored message keeps about it.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `send` command")
)]
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ResolvedSender {
    pub(super) sender:      Sender,
    /// Absent when a reply cannot reach the sender.
    pub(super) reply_route: Option<ReplyRoute>,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum SenderError {
    #[error("no record names the sender; use `--from`")]
    NoName,
    #[error(transparent)]
    Home(#[from] HomeError),
}

/// Finds the conversation that started this command and its staff member.
#[expect(dead_code, reason = "first user: the `send` command")]
fn resolve_sender(
    name: SenderName,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<ResolvedSender, SenderError> {
    let caller = Caller {
        codex_thread: env::var(CODEX_THREAD).ok().filter(|id| !id.is_empty()),
        process:      Pid::from(process::id()),
        sessions:     constants::session_records()?,
        staff:        constants::staff_record()?,
    };
    caller.resolve(name, settings, budget)
}

/// Where the crate looks for the conversation of the sender.
pub(super) struct Caller {
    pub(super) codex_thread: Option<String>,
    /// Only the parents of this process can be the sender.
    pub(super) process:      Pid,
    /// The folder of the Claude session records.
    pub(super) sessions:     PathBuf,
    /// The staff record.
    pub(super) staff:        PathBuf,
}

impl Caller {
    pub(super) fn resolve(
        &self,
        name: SenderName,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<ResolvedSender, SenderError> {
        let native_id = match (self.conversation(budget), &name) {
            (Ok(native_id), _) => native_id,
            (Err(reason), SenderName::Given(name)) => {
                return Ok(ResolvedSender {
                    sender:      Sender {
                        name:     name.clone(),
                        identity: SenderIdentity::Unavailable { reason },
                    },
                    reply_route: None,
                });
            },
            (Err(_), SenderName::FromRecord) => return Err(SenderError::NoName),
        };
        let row = self.staff_row(&native_id, budget);
        let (address, record_name, identity) = match row {
            Some(row) => (
                format!("{STAFF_PREFIX}{}", row.id),
                row.name,
                SenderIdentity::Staff {
                    staff_id: row.id,
                    native_id,
                },
            ),
            None => (
                native_id.to_string(),
                native_id.to_string(),
                SenderIdentity::Session { native_id },
            ),
        };
        Ok(ResolvedSender {
            sender:      Sender {
                name: match name {
                    SenderName::FromRecord => record_name,
                    SenderName::Given(name) => name,
                },
                identity,
            },
            reply_route: settings
                .machines
                .this
                .clone()
                .map(|machine| ReplyRoute { address, machine }),
        })
    }

    fn conversation(&self, budget: &mut Budget) -> Result<NativeId, UnavailableReason> {
        if let Some(id) = &self.codex_thread {
            return NativeId::new(Family::Codex, id).map_err(|_| UnavailableReason::NoSession);
        }
        let mut pid = self.process;
        for _ in 0..PARENT_STEPS {
            pid = system_process::parent(pid, budget)?;
            if let Some(native_id) = self.session_of(pid, budget)? {
                return Ok(native_id);
            }
        }
        Err(UnavailableReason::NoSession)
    }

    /// The conversation of the process `pid`. The record of an earlier process with the same
    /// `Pid` can stay, so the start must also be the same.
    fn session_of(
        &self,
        pid: Pid,
        budget: &mut Budget,
    ) -> Result<Option<NativeId>, UnavailableReason> {
        let file = match File::open(self.sessions.join(format!("{pid}.json"))) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(UnavailableReason::RecordUnreadable),
        };
        let record: SessionRecord = bounded::read_capped(file, SESSION_LIMITS.bytes, budget)
            .ok()
            .and_then(|text| json_shape::parse(&text, SESSION_LIMITS).ok())
            .ok_or(UnavailableReason::RecordUnreadable)?;
        if record.pid != pid || record.proc_start != system_process::process_start(pid, budget)? {
            return Ok(None);
        }
        NativeId::new(Family::Claude, &record.session_id)
            .map(Some)
            .map_err(|_| UnavailableReason::RecordUnreadable)
    }

    /// The one staff member with this current conversation. An error of the staff record gives no
    /// row, because the conversation alone already identifies the sender.
    fn staff_row(&self, native_id: &NativeId, budget: &mut Budget) -> Option<StaffRow> {
        let mut rows = staff_index::lookup(&self.staff, &IndexKey::from(native_id), budget).ok()?;
        let row = rows.pop().filter(|_| rows.is_empty())?;
        (row.native_id().ok()?.as_ref() == Some(native_id)).then_some(row)
    }
}

/// The part of a Claude session record that identifies the conversation of a process.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionRecord {
    pid:        Pid,
    session_id: String,
    proc_start: ProcessStart,
}

impl From<ProcessError> for UnavailableReason {
    /// A used budget does not prove that the sender has no session.
    fn from(error: ProcessError) -> Self {
        match error {
            ProcessError::Budget { .. } => Self::RecordUnreadable,
            _ => Self::NoSession,
        }
    }
}
