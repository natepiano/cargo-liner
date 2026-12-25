//! The part of the journal that a session index represents, and the records after it.

use std::fs::File;
use std::fs::Metadata;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::JournalError;
use super::JournalEvent;
use super::JournalFileIdentity;
use super::decode_complete_records;
use crate::ids::ProjectionGeneration;
use crate::ledger::FileOperationError;
use crate::ledger::constants::FIRST_SESSION_RECORD_READ_BYTES;
use crate::ledger::constants::INSPECT_JOURNAL;
use crate::ledger::constants::JOURNAL_FILE_NAME;
use crate::ledger::constants::MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES;
use crate::ledger::constants::OPEN_JOURNAL;
use crate::ledger::constants::READ_JOURNAL;
use crate::ledger::constants::SEEK_JOURNAL;

/// The complete journal prefix represented by a session index.
#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct SessionJournalPosition {
    #[serde(flatten)]
    pub(super) file:       JournalFileIdentity,
    pub(super) end:        u64,
    pub(super) generation: ProjectionGeneration,
}

impl SessionJournalPosition {
    pub(crate) fn is_current(self, directory: &Path) -> bool {
        let Ok(mut journal) = File::open(directory.join(JOURNAL_FILE_NAME)) else {
            return false;
        };
        journal.metadata().is_ok_and(|metadata| {
            self.end == metadata.len() && self.matches_prefix(&mut journal, &metadata)
        })
    }

    /// The journal bytes between an earlier position and this one.
    pub(crate) const fn bytes_after(self, earlier: Self) -> u64 {
        self.end.saturating_sub(earlier.end)
    }

    pub(super) fn matches_prefix(self, journal: &mut File, metadata: &Metadata) -> bool {
        if self.file != JournalFileIdentity::from(metadata) || self.end > metadata.len() {
            return false;
        }
        if self.end == 0 {
            return self.generation == ProjectionGeneration::from(0);
        }

        let mut bytes = Vec::new();
        let maximum = MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES as u64 + 1;
        let mut size = FIRST_SESSION_RECORD_READ_BYTES;
        // Find the record before the saved offset. Most records fit in the first read.
        loop {
            let start = self.end.saturating_sub(size);
            let Ok(length) = usize::try_from(self.end - start) else {
                return false;
            };
            bytes.resize(length, 0);
            if journal.seek(SeekFrom::Start(start)).is_err()
                || journal.read_exact(&mut bytes).is_err()
            {
                return false;
            }
            let Some(record_end) = bytes.strip_suffix(b"\n") else {
                return false;
            };
            let previous_end = record_end.iter().rposition(|byte| *byte == b'\n');
            if start == 0 || previous_end.is_some() {
                let record = &record_end[previous_end.map_or(0, |index| index + 1)..];
                return serde_json::from_slice::<JournalGenerationHeader>(record)
                    .is_ok_and(|header| header.projection_generation == self.generation);
            }
            if size == maximum {
                return false;
            }
            size = (size * 2).min(maximum);
        }
    }
}

#[derive(Deserialize)]
pub(super) struct JournalGenerationHeader {
    pub(super) projection_generation: ProjectionGeneration,
}

/// The positions on either side of one durable append.
pub(crate) enum SessionJournalAppend {
    Empty,
    Written(WrittenSessionJournalAppend),
}

/// A durable append and the byte offset where it began.
pub(crate) struct WrittenSessionJournalAppend {
    pub(super) start: u64,
    pub(super) end:   SessionJournalPosition,
}

impl WrittenSessionJournalAppend {
    pub(crate) fn continues(&self, position: SessionJournalPosition) -> bool {
        position.file == self.end.file && position.end == self.start
    }

    pub(crate) const fn position(&self) -> SessionJournalPosition { self.end }
}

/// What a read of only the records after a position found.
pub(crate) enum SessionJournalTailRead {
    /// The read applied each complete record and ended here.
    ReadTo(SessionJournalPosition),
    /// The position names no prefix of the journal, so the read applied no record.
    PositionNotFound,
}

/// Fold the records after a validated prefix, or fold the whole journal.
pub(crate) fn read_session_journal(
    directory: &Path,
    position: Option<SessionJournalPosition>,
    apply: impl FnMut(JournalEvent),
) -> Result<SessionJournalPosition, JournalError> {
    let path = &directory.join(JOURNAL_FILE_NAME);
    let (mut journal, metadata) = open_session_journal(path)?;
    let position = position.filter(|position| position.matches_prefix(&mut journal, &metadata));
    read_session_records(path, &mut journal, &metadata, position, apply)
}

/// Read only the records after `position`.
pub(crate) fn read_session_journal_after(
    directory: &Path,
    position: SessionJournalPosition,
    apply: impl FnMut(JournalEvent),
) -> Result<SessionJournalTailRead, JournalError> {
    let path = &directory.join(JOURNAL_FILE_NAME);
    let (mut journal, metadata) = open_session_journal(path)?;
    if !position.matches_prefix(&mut journal, &metadata) {
        return Ok(SessionJournalTailRead::PositionNotFound);
    }
    read_session_records(path, &mut journal, &metadata, Some(position), apply)
        .map(SessionJournalTailRead::ReadTo)
}

pub(super) fn open_session_journal(path: &Path) -> Result<(File, Metadata), JournalError> {
    let journal = File::open(path).map_err(FileOperationError::at(OPEN_JOURNAL, path))?;
    let metadata = journal
        .metadata()
        .map_err(FileOperationError::at(INSPECT_JOURNAL, path))?;
    Ok((journal, metadata))
}

fn read_session_records(
    path: &Path,
    journal: &mut File,
    metadata: &Metadata,
    position: Option<SessionJournalPosition>,
    mut apply: impl FnMut(JournalEvent),
) -> Result<SessionJournalPosition, JournalError> {
    let start = position.map_or(0, |position| position.end);
    let mut generation = position.map_or_else(
        || ProjectionGeneration::from(0),
        |position| position.generation,
    );
    journal
        .seek(SeekFrom::Start(start))
        .map_err(FileOperationError::at(SEEK_JOURNAL, path))?;
    let mut bytes = Vec::new();
    journal
        .read_to_end(&mut bytes)
        .map_err(FileOperationError::at(READ_JOURNAL, path))?;
    let complete = decode_complete_records(&bytes, 1, |event, _| {
        generation = event.projection_generation();
        apply(event);
    })
    .map_err(JournalError::at(path))?;
    let complete = u64::try_from(complete)
        .map_err(|error| JournalError::JournalTooLarge(path.to_owned(), error))?;
    Ok(SessionJournalPosition {
        file: JournalFileIdentity::from(metadata),
        end: start + complete,
        generation,
    })
}
