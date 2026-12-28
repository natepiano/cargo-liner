//! The proof that a Claude conversation recorded an input.
//!
//! Claude adds each input that a conversation takes to the transcript of that conversation. An idle
//! conversation gets a `user` record. A conversation at work gets an `attachment` record when its
//! running step ends.
//!
//! The `enqueue` record comes before them. It proves only that the input queue got the input,
//! because an input can leave the queue without an arrival.

use std::fs;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;

use super::body;
use super::constants::ENVELOPE_CLOSE;
use super::constants::ENVELOPE_OPEN;
use super::constants::MAX_PROJECTS;
use super::constants::RECORD_FIELD_BYTES;
use super::constants::TEXT_COPIES;
use super::constants::TRANSCRIPT_EXTENSION;
use super::frame;
use super::matches::Matches;
use crate::bounded::file_tail;
use crate::bounded::file_tail::Cursor;
use crate::budget::Budget;
use crate::transport::ExpectedText;
use crate::transport::ReceiptCheck;
use crate::transport::RouteError;
use crate::transport::constants::ALLOWANCE_BESIDE_RECORD;
use crate::transport::constants::JSON_QUOTES;
use crate::transport::receipt;
use crate::transport::receipt::Trace;

/// One record of a transcript that holds an input. Each other record has another form.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum InputRecord {
    /// The conversation was idle.
    User {
        #[serde(rename = "sessionId")]
        session: String,
        #[serde(rename = "isSidechain")]
        thread:  Thread,
        message: Message,
        origin:  Origin,
    },
    /// The conversation was at work.
    Attachment {
        #[serde(rename = "sessionId")]
        session:    String,
        #[serde(rename = "isSidechain")]
        thread:     Thread,
        attachment: Attachment,
    },
    /// The input queue changed.
    QueueOperation {
        #[serde(rename = "sessionId")]
        session:   String,
        operation: Operation,
        content:   String,
    },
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
struct Message {
    content: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Attachment {
    QueuedCommand { prompt: String, origin: Origin },
}

/// A change of the input queue. Each other change proves nothing.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Enqueue,
}

/// The sender of an input. Claude sets it, so the text of another input cannot imitate it.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Origin {
    Peer,
}

/// The input that a submission makes in the transcript of its recipient.
struct ExpectedInput<'check> {
    session: &'check str,
    /// The encoded text between the tags of the envelope.
    body:    &'check ExpectedText,
}

impl ExpectedInput<'_> {
    /// The bytes that a check needs for each record that can hold this input.
    const fn smallest_check(&self) -> u64 {
        smallest_check(self.body.json_bytes().saturating_sub(JSON_QUOTES))
    }

    fn trace_in(&self, record: &[u8]) -> Trace {
        let Ok(record) = serde_json::from_slice::<InputRecord>(record) else {
            return Trace::Absent;
        };
        let (session, text, trace) = match record {
            InputRecord::User {
                session,
                thread: Thread::Main,
                message: Message { content },
                origin: Origin::Peer,
            } => (session, content, Trace::Read),
            InputRecord::Attachment {
                session,
                thread: Thread::Main,
                attachment:
                    Attachment::QueuedCommand {
                        prompt,
                        origin: Origin::Peer,
                    },
            } => (session, prompt, Trace::Read),
            InputRecord::QueueOperation {
                session,
                operation: Operation::Enqueue,
                content,
            } => (session, content, Trace::Queued),
            InputRecord::User {
                thread: Thread::Side,
                ..
            }
            | InputRecord::Attachment {
                thread: Thread::Side,
                ..
            } => return Trace::Absent,
        };
        if session == self.session && peer_body(&text).is_some_and(|body| self.body.is(body)) {
            trace
        } else {
            Trace::Absent
        }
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
    let path = transcript(projects, session, budget, Matches::All)?;
    Ok(file_tail::cursor_at_end(&path, budget)?)
}

/// What `check` looks for after the submission of `text`.
pub(in crate::transport) fn expected_text(text: &str) -> ExpectedText {
    ExpectedText::of(&body::encode(text))
}

/// Whether `record`, one record of a transcript, proves that the conversation `session` read the
/// input with the body `body`. The record of the input queue is no proof.
pub(in crate::transport) fn proves_read(record: &[u8], session: &str, body: &ExpectedText) -> bool {
    let expected = ExpectedInput { session, body };
    matches!(expected.trace_in(record), Trace::Read)
}

/// Looks for the input with the body `body` in the records after `cursor`, and moves `cursor` after
/// the records that do not confirm it. `cursor` stays before the record that confirms the input, so
/// a repeated check also gives `ReceiptCheck::Confirmed`. It moves after the record of the input
/// queue, so the caller keeps the answer `ReceiptCheck::Queued`. A stop after that record gives
/// `ReceiptCheck::QueuedThenStopped`.
pub(super) fn check(
    cursor: &mut Cursor,
    session: &str,
    body: &ExpectedText,
    budget: &mut Budget,
) -> ReceiptCheck {
    let expected = ExpectedInput { session, body };
    receipt::check(cursor, expected.smallest_check(), budget, |record| {
        expected.trace_in(record)
    })
}

/// Finds the transcript by the ID of the conversation. The name of the project folder does not
/// help, because the transcript stays in its first folder when the conversation changes its folder.
pub(super) fn transcript(
    projects: &Path,
    session: &str,
    budget: &Budget,
    matches: Matches,
) -> Result<PathBuf, RouteError> {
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
        if matches!(matches, Matches::First) {
            return Ok(path);
        }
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
