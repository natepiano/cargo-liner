//! The proof that a Claude conversation recorded an input.
//!
//! Claude adds each input that a conversation takes to the transcript of that conversation. An idle
//! conversation gets a `user` record. A conversation at work gets an `attachment` record when its
//! running step ends. The records of the input queue prove nothing, because an input can leave the
//! queue without an arrival.

use std::fs;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;

use super::body;
use super::constants::ALLOWANCE_BESIDE_RECORD;
use super::constants::ENVELOPE_CLOSE;
use super::constants::ENVELOPE_OPEN;
use super::constants::JSON_QUOTES;
use super::constants::MAX_PROJECTS;
use super::constants::RECORD_FIELD_BYTES;
use super::constants::TEXT_COPIES;
use super::constants::TRANSCRIPT_EXTENSION;
use super::frame;
use crate::bounded::file_tail;
use crate::bounded::file_tail::Cursor;
use crate::bounded::file_tail::RecordLimits;
use crate::bounded::file_tail::TailStop;
use crate::bounded::file_tail::Visit;
use crate::budget::Budget;
use crate::transport::ReceiptCheck;
use crate::transport::RouteError;
use crate::transport::StopReason;

/// One record of a transcript that holds an input. Each other record has another form.
#[derive(Deserialize)]
struct InputRecord {
    #[serde(rename = "sessionId")]
    session: String,
    #[serde(rename = "isSidechain")]
    thread:  Thread,
    #[serde(flatten)]
    input:   Input,
}

/// The part of a conversation that a record belongs to.
#[derive(Deserialize)]
#[serde(from = "bool")]
enum Thread {
    Main,
    /// A helper agent of the conversation.
    Side,
}

impl From<bool> for Thread {
    fn from(is_sidechain: bool) -> Self { if is_sidechain { Self::Side } else { Self::Main } }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Input {
    /// The conversation was idle.
    User { message: Message, origin: Origin },
    /// The conversation was at work.
    Attachment { attachment: Attachment },
}

#[derive(Deserialize)]
struct Message {
    content: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Attachment {
    QueuedCommand { prompt: String, origin: Origin },
}

/// The sender of an input. Claude sets it, so the text of another input cannot imitate it.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Origin {
    Peer,
}

/// The input that a submission makes in the transcript of its recipient.
struct ExpectedInput<'session> {
    session: &'session str,
    /// The encoded text between the tags of the envelope.
    body:    String,
}

impl ExpectedInput<'_> {
    /// The bytes that a check needs for each record that can hold this input.
    fn smallest_check(&self) -> u64 {
        let json = Value::from(self.body.as_str()).to_string();
        smallest_check((json.len() as u64).saturating_sub(JSON_QUOTES))
    }

    fn is_in(&self, record: &[u8]) -> bool {
        let Ok(InputRecord {
            session,
            thread: Thread::Main,
            input,
        }) = serde_json::from_slice(record)
        else {
            return false;
        };
        let text = match input {
            Input::User {
                message: Message { content },
                origin: Origin::Peer,
            } => content,
            Input::Attachment {
                attachment:
                    Attachment::QueuedCommand {
                        prompt,
                        origin: Origin::Peer,
                    },
            } => prompt,
        };
        session == self.session && peer_body(&text) == Some(self.body.as_str())
    }
}

/// The bytes that a check needs for the largest record of an input. The text of the input has
/// `text_bytes` bytes between its quotes in JSON.
pub(crate) const fn smallest_check(text_bytes: u64) -> u64 {
    text_bytes
        .saturating_add(JSON_QUOTES)
        .saturating_mul(TEXT_COPIES)
        .saturating_add(RECORD_FIELD_BYTES as u64)
        .saturating_add(ALLOWANCE_BESIDE_RECORD)
}

/// The end of the transcript of the conversation `session`. The folder `projects` has one folder
/// for each project, and the transcript is in one of them.
pub(super) fn transcript_end(
    projects: &Path,
    session: &str,
    budget: &mut Budget,
) -> Result<Cursor, RouteError> {
    let path = transcript(projects, session, budget)?;
    Ok(file_tail::cursor_at_end(&path, budget)?)
}

/// Looks for the input of `text` in the records after `cursor`, and moves `cursor` after the
/// records that are not the input. `cursor` stays before the input, so a repeated check gives the
/// same answer.
pub(super) fn check(
    cursor: &mut Cursor,
    session: &str,
    text: &str,
    budget: &mut Budget,
) -> ReceiptCheck {
    let expected = ExpectedInput {
        session,
        body: body::encode(text),
    };
    let smallest_check = expected.smallest_check();
    let readable = budget.reads.remaining();
    let record_bytes = smallest_check
        .min(readable)
        .saturating_sub(ALLOWANCE_BESIDE_RECORD);
    let limits = RecordLimits {
        record_bytes: usize::try_from(record_bytes).unwrap_or(usize::MAX),
    };
    let mut found = ReceiptCheck::NotFound;
    loop {
        let result = file_tail::read_records(cursor, limits, budget, |record| {
            if expected.is_in(record) {
                found = ReceiptCheck::Confirmed;
                Visit::Stop
            } else {
                Visit::Continue
            }
        });
        let (next, answer) = match result {
            Ok(_) if found == ReceiptCheck::Confirmed => return found,
            Ok(next) => (next, found),
            // The record is too large for the input, so the input can only be after it.
            Err(TailStop::OversizedRecord(next)) if readable >= smallest_check => {
                *cursor = next;
                continue;
            },
            Err(TailStop::Allowance(next)) => (next, ReceiptCheck::Stopped(StopReason::Allowance)),
            Err(TailStop::Deadline(next)) => (next, ReceiptCheck::Stopped(StopReason::Deadline)),
            // The record can be the input. The cursor stays before it for a check that can read it.
            Err(TailStop::OversizedRecord(_)) => {
                return ReceiptCheck::Stopped(StopReason::OversizedRecord);
            },
            Err(TailStop::Replaced) => return ReceiptCheck::Stopped(StopReason::Replaced),
            Err(TailStop::Truncated) => return ReceiptCheck::Stopped(StopReason::Truncated),
            Err(TailStop::PositionLost) => return ReceiptCheck::Stopped(StopReason::PositionLost),
            Err(TailStop::Compressed) => return ReceiptCheck::Stopped(StopReason::Compressed),
            Err(TailStop::Io(_)) => return ReceiptCheck::Stopped(StopReason::Unreadable),
        };
        *cursor = next;
        return answer;
    }
}

/// Finds the transcript by the ID of the conversation. The name of the project folder does not
/// help, because the transcript stays in its first folder when the conversation changes its folder.
fn transcript(projects: &Path, session: &str, budget: &Budget) -> Result<PathBuf, RouteError> {
    let name = format!("{session}.{TRANSCRIPT_EXTENSION}");
    let mut found = None;
    for (index, project) in fs::read_dir(projects)?.enumerate() {
        budget.deadline.remaining()?;
        if index == MAX_PROJECTS {
            return Err(RouteError::Read(Error::other(format!(
                "the folder of the transcripts has more than {MAX_PROJECTS} projects"
            ))));
        }
        // A project folder can be a link to another one, so only the real path shows a second file.
        let path = match fs::canonicalize(project?.path().join(&name)) {
            Ok(path) => path,
            Err(error) => match error.kind() {
                ErrorKind::NotFound | ErrorKind::NotADirectory => continue,
                _ => return Err(error.into()),
            },
        };
        if found.as_ref().is_some_and(|other| *other != path) {
            return Err(RouteError::SeveralTranscripts);
        }
        found = Some(path);
    }
    found.ok_or(RouteError::NoTranscript)
}

/// The body of the first envelope in `text`. Claude puts its own words around the envelope. The
/// body has no tag of an envelope, because the encoder escapes each one.
fn peer_body(text: &str) -> Option<&str> {
    let envelope = &text[text.find(ENVELOPE_OPEN)?..];
    let end = envelope.find(ENVELOPE_CLOSE)? + ENVELOPE_CLOSE.len();
    frame::envelope_body(&envelope[..end])
}
