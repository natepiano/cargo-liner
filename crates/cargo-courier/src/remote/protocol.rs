//! The header and the reply of a request. Each one is one line of JSON.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::mem;
use std::string::FromUtf8Error;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error as SerdeError;

use super::answer;
use super::answer::Answer;
use super::constants::LINE_END;
use super::constants::PROTOCOL_VERSION;
use crate::address::AddressError;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::budget::RemainingBudget;
use crate::config::Settings;
use crate::constants::PROGRAM;
use crate::constants::RECEIVE;
use crate::identity::Checksum;
use crate::identity::MessageId;
use crate::mailbox::AdmitRefusal;
use crate::mailbox::AdmitRequest;
use crate::mailbox::ResultQuery;
use crate::message::Timestamp;
use crate::outcome::Outcome;
use crate::routing::RoutingError;

/// The header. For `Action::New` and `Action::Retry`, the text of the message follows it.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Request {
    #[serde(rename = "v")]
    pub(super) version:          u64,
    pub(super) settings_version: u64,
    pub(super) sender_clock:     Timestamp,
    pub(super) remaining:        RemainingBudget,
    #[serde(flatten)]
    pub(super) action:           Action,
}

impl Request {
    pub(super) fn check(&self, now: Timestamp, settings: &Settings) -> Result<(), RequestError> {
        if self.version != PROTOCOL_VERSION {
            return Err(RequestError::ProtocolVersion(self.version));
        }
        if self.settings_version != settings.version {
            return Err(RequestError::SettingsVersion {
                sender:   self.settings_version,
                receiver: settings.version,
            });
        }
        // One of the two is zero.
        let skew = now
            .since(self.sender_clock)
            .max(self.sender_clock.since(now));
        if skew > settings.clock_skew {
            return Err(RequestError::ClockSkew);
        }
        Ok(())
    }
}

/// Why a request did not store its message.
#[derive(Debug, thiserror::Error)]
pub(super) enum RequestError {
    #[error("the request has protocol version {0}, and this program has {PROTOCOL_VERSION}")]
    ProtocolVersion(u64),
    #[error("the sender has settings version {sender}, and this machine has {receiver}")]
    SettingsVersion { sender: u64, receiver: u64 },
    #[error("the clocks of the two machines differ too much")]
    ClockSkew,
    #[error("the header has the text of the message")]
    TextInHeader,
    #[error("the text of the message cannot be read")]
    Text(#[source] ReadError),
    #[error("the text of the message does not have its checksum")]
    Checksum,
    #[error("the text of the message is not UTF-8")]
    NotText(#[from] FromUtf8Error),
    #[error(transparent)]
    Address(#[from] AddressError),
    #[error(transparent)]
    Routing(#[from] RoutingError),
    #[error("`{0}` is another recipient on this machine")]
    OtherRecipient(String),
    #[error(transparent)]
    Admission(#[from] AdmitRefusal),
}

impl From<RequestError> for Answer {
    /// The answer for a message that no earlier request can have stored.
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::Admission(refusal) => refusal.into(),
            RequestError::Routing(ref cause) if cause.outcome() == Outcome::Failed => {
                Self::Failed {
                    detail: answer::detail(error),
                }
            },
            error => Self::Refused {
                detail: answer::detail(error),
            },
        }
    }
}

/// What the receiver does.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Action {
    New(Box<Mail>),
    /// The same as `New` for a message that an earlier request can have stored. Its answer never
    /// says that nothing is stored, because the sender would then send a second copy.
    Retry(Box<Mail>),
    /// Changes nothing.
    Status(ResultQuery),
}

impl Action {
    pub(super) const fn id(&self) -> MessageId {
        match self {
            Self::New(mail) | Self::Retry(mail) => mail.admit_request.message.id,
            Self::Status(query) => query.id,
        }
    }

    /// Takes the text that goes after the header. It is empty for `Action::Status`.
    pub(super) fn take_text(&mut self) -> String {
        match self {
            Self::New(mail) | Self::Retry(mail) => mem::take(&mut mail.admit_request.message.body),
            Self::Status(_) => String::new(),
        }
    }
}

/// A message and the facts for its text. In a header the body of the message is empty, because the
/// text comes after the header.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Mail {
    #[serde(flatten)]
    pub(super) admit_request: AdmitRequest,
    body_bytes:               u64,
    body_checksum:            Checksum,
}

impl Mail {
    /// Reads the text after the header and gives it to the message. A text that is too large is an
    /// error without a wait for it.
    pub(super) fn read_text(
        self,
        input: &mut impl Read,
        budget: &mut Budget,
        settings: &Settings,
    ) -> Result<AdmitRequest, RequestError> {
        let mut admit_request = self.admit_request;
        if !admit_request.message.body.is_empty() {
            return Err(RequestError::TextInHeader);
        }
        let length = bounded::check_length(self.body_bytes, settings.body_bytes)
            .map_err(RequestError::Text)?;
        let text = bounded::read_capped(input.take(self.body_bytes), length, budget)
            .map_err(RequestError::Text)?;
        if text.len() < length {
            let error = Error::from(ErrorKind::UnexpectedEof);
            return Err(RequestError::Text(error.into()));
        }
        if Checksum::of(&text) != self.body_checksum {
            return Err(RequestError::Checksum);
        }
        admit_request.message.body = String::from_utf8(text)?;
        Ok(admit_request)
    }
}

impl From<AdmitRequest> for Mail {
    fn from(admit_request: AdmitRequest) -> Self {
        let text = &admit_request.message.body;
        Self {
            body_bytes: text.len() as u64,
            body_checksum: Checksum::of(text),
            admit_request,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Reply {
    #[serde(rename = "v")]
    pub(super) version:    u64,
    /// Absent when the receiver could not read the header.
    pub(super) id:         Option<MessageId>,
    #[serde(flatten)]
    pub(super) answer:     Answer,
    /// All bytes that the receiver read for this request.
    pub(super) bytes_read: u64,
}

/// The first line that `receive` writes. The sender gives no byte of a request before this line, so
/// a request never goes to another program.
pub(super) fn ready_line() -> String { format!("{PROGRAM} {RECEIVE} {PROTOCOL_VERSION}") }

/// The JSON of a header or a reply with its line end.
pub(super) fn to_line(value: &impl Serialize) -> Result<Vec<u8>, SerdeError> {
    let mut line = serde_json::to_vec(value)?;
    line.push(LINE_END);
    Ok(line)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use tempfile::TempDir;

    use super::Action;
    use super::Mail;
    use super::Settings;
    use crate::budget::tests;
    use crate::remote::fixture;
    use crate::remote::fixture::ID;

    #[test]
    fn the_text_of_mail_goes_after_the_header_and_comes_back() {
        let body = "First line.\nSecond \"line\".";
        let message = fixture::mail(ID, body).admit_request.message;
        let folder = TempDir::new().unwrap();
        let settings = Settings::load(folder.path());

        let mut action = Action::Retry(Box::new(fixture::mail(ID, body)));
        let text = action.take_text();
        assert_eq!(text, body);
        let header = serde_json::to_string(&action).unwrap();
        assert!(!header.contains("line"), "{header}");

        let received: Mail = serde_json::from_str(&header).unwrap();
        let admit_request = received
            .read_text(&mut text.as_bytes(), &mut tests::ample(), &settings)
            .unwrap();
        assert_eq!(admit_request.message, message);
    }
}
