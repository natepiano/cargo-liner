//! The original sender of a message.

use std::env;
use std::path::PathBuf;
use std::process;

use super::constants::CODEX_THREAD;
use super::constants::PARENT_STEPS;
use super::error::RoutingError;
use super::lookup;
use super::staff_index;
use super::staff_index::IndexKey;
use super::staff_row::StaffRow;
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
use crate::outcome::Outcome;
use crate::process as system_process;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::transport::claude::session_record;
use crate::transport::claude::session_record::RecordError;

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
    /// The staff record can know a better name and a staff ID for the sender.
    #[error(transparent)]
    Routing(#[from] RoutingError),
}

impl SenderError {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "first user: the `send` command")
    )]
    pub(super) const fn outcome(&self) -> Outcome {
        match self {
            Self::NoName => Outcome::Refused,
            Self::Home(_) => Outcome::Failed,
            Self::Routing(error) => error.outcome(),
        }
    }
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
        let row = self.staff_row(&native_id, budget)?;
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

    /// The conversation that started this command.
    ///
    /// `CODEX_THREAD_ID` comes first. A Codex command that a Claude session starts has both, and
    /// its sender is the Codex conversation. A Claude session below a Codex process is not a case
    /// that exists here.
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

    /// The conversation of the process `pid`.
    fn session_of(
        &self,
        pid: Pid,
        budget: &mut Budget,
    ) -> Result<Option<NativeId>, UnavailableReason> {
        let path = self.sessions.join(format!("{pid}.json"));
        let record = match session_record::read(&path, budget) {
            Ok(record) => record,
            Err(RecordError::Absent) => return Ok(None),
            Err(_) => return Err(UnavailableReason::RecordUnreadable),
        };
        if record.pid != pid || record.proc_start != system_process::process_start(pid, budget)? {
            return Ok(None);
        }
        NativeId::new(Family::Claude, &record.session_id)
            .map(Some)
            .map_err(|_| UnavailableReason::RecordUnreadable)
    }

    /// The one staff member with this current conversation. An error of the staff record is not an
    /// absent row, because it can hide a member that the record knows.
    fn staff_row(
        &self,
        native_id: &NativeId,
        budget: &mut Budget,
    ) -> Result<Option<StaffRow>, RoutingError> {
        let mut members = Vec::new();
        for row in staff_index::lookup(&self.staff, &IndexKey::from(native_id), budget)? {
            // The index key has no family, so a row can have the same ID in the other family. A row
            // that names no family is the member, because a sender needs no route.
            let member = match row.native_id() {
                Ok(id) => id.as_ref() == Some(native_id),
                Err(RoutingError::NoFamily(_)) => true,
                Err(error) => return Err(error),
            };
            if member {
                members.push(row);
            }
        }
        lookup::only(&native_id.to_string(), members)
    }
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
