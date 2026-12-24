//! The records that a program adds to the end of a file.

use std::fs::File;
use std::fs::Metadata;
use std::io::Error;
use std::io::Seek;
use std::io::SeekFrom;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::CountedReader;
use super::ReadError;
use super::constants::CHUNK_BYTES;
use super::constants::COMPRESSED_MARKS;
use super::constants::RECORD_END;
use crate::budget::Budget;

/// The file behind a path. A new file at the same path has another identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileIdentity {
    device: u64,
    inode:  u64,
}

impl From<&Metadata> for FileIdentity {
    fn from(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode:  metadata.ino(),
        }
    }
}

/// The byte before `Cursor::offset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PreviousByte {
    StartOfFile,
    Byte(u8),
}

/// A position in one file. The bytes before it are never read again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cursor {
    path:          PathBuf,
    identity:      FileIdentity,
    offset:        u64,
    previous_byte: PreviousByte,
}

/// The limits of the records that `read_records` holds in memory.
#[derive(Clone, Copy, Debug)]
pub(super) struct RecordLimits {
    pub(super) record_bytes: usize,
}

/// The answer of the caller after each record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Visit {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "first user: the receipt checks")
    )]
    Continue,
    Stop,
}

/// Why `cursor_at_end` gave no `Cursor`.
#[derive(Debug, thiserror::Error)]
pub(super) enum TailError {
    #[error("the file became shorter during the read")]
    Truncated,
    #[error(transparent)]
    Read(#[from] ReadError),
}

/// Why `read_records` stopped before the end of the file. A `Cursor` in a variant is after the
/// last record that the caller got.
#[derive(Debug, thiserror::Error)]
pub(super) enum TailStop {
    #[error("another file is at the path")]
    Replaced,
    #[error("the file is shorter than the saved position")]
    Truncated,
    #[error("the byte before the saved position changed")]
    PositionLost,
    #[error("the file is compressed")]
    Compressed,
    #[error("a record is larger than its limit")]
    OversizedRecord,
    #[error("the attempt has no byte left to read")]
    Allowance(Cursor),
    #[error("the deadline passed")]
    Deadline(Cursor),
    #[error(transparent)]
    Io(#[from] Error),
}

impl TailStop {
    fn after(cursor: Cursor, read_error: ReadError) -> Self {
        match read_error {
            ReadError::TooLarge => Self::OversizedRecord,
            ReadError::Allowance(_) => Self::Allowance(cursor),
            ReadError::Deadline(_) => Self::Deadline(cursor),
            ReadError::Io(error) => Self::Io(error),
        }
    }
}

/// What `read_records` does with the bytes before the next `RECORD_END`.
enum Progress {
    /// The `Cursor` was inside a record, and the rest of that record is not used.
    Skip,
    Collect,
}

/// The position after the last byte of the file. It reads one byte.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the receipt checks")
)]
pub(super) fn cursor_at_end(path: &Path, budget: &mut Budget) -> Result<Cursor, TailError> {
    let mut file = File::open(path).map_err(ReadError::from)?;
    let metadata = file.metadata().map_err(ReadError::from)?;
    let offset = metadata.len();
    let previous_byte = match offset.checked_sub(1) {
        None => PreviousByte::StartOfFile,
        Some(last) => {
            file.seek(SeekFrom::Start(last)).map_err(ReadError::from)?;
            let mut byte = [0];
            if CountedReader::new(file, budget).read(&mut byte)? == 0 {
                return Err(TailError::Truncated);
            }
            PreviousByte::Byte(byte[0])
        },
    };
    Ok(Cursor {
        path: path.to_owned(),
        identity: FileIdentity::from(&metadata),
        offset,
        previous_byte,
    })
}

/// Gives each complete record after `cursor` to `visit`, without its line end.
///
/// The returned `Cursor` is after the last complete record. A record with no line end yet stays
/// for the next call.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the receipt checks")
)]
pub(super) fn read_records(
    cursor: &Cursor,
    limits: RecordLimits,
    budget: &mut Budget,
    mut visit: impl FnMut(&[u8]) -> Visit,
) -> Result<Cursor, TailStop> {
    let mut reader = CountedReader::new(open_at(cursor, budget)?, budget);
    let mut progress = match cursor.previous_byte {
        PreviousByte::StartOfFile | PreviousByte::Byte(RECORD_END) => Progress::Collect,
        PreviousByte::Byte(_) => Progress::Skip,
    };
    let mut cursor = cursor.clone();
    let mut offset = cursor.offset;
    let mut record = Vec::new();
    let mut chunk = [0; CHUNK_BYTES];
    loop {
        let count = match reader.read(&mut chunk) {
            Ok(0) => return Ok(cursor),
            Ok(count) => count,
            Err(error) => return Err(TailStop::after(cursor, error)),
        };
        let mut rest = &chunk[..count];
        if offset == 0 && COMPRESSED_MARKS.iter().any(|mark| rest.starts_with(mark)) {
            return Err(TailStop::Compressed);
        }
        offset += count as u64;
        while let Some(end) = rest.iter().position(|byte| *byte == RECORD_END) {
            let part = &rest[..end];
            rest = &rest[end + 1..];
            if matches!(progress, Progress::Collect) {
                collect(&mut record, part, limits)?;
            }
            cursor.offset = offset - rest.len() as u64;
            cursor.previous_byte = PreviousByte::Byte(RECORD_END);
            if matches!(progress, Progress::Skip) {
                progress = Progress::Collect;
                continue;
            }
            let answer = visit(&record);
            record.clear();
            if answer == Visit::Stop {
                return Ok(cursor);
            }
        }
        if matches!(progress, Progress::Collect) {
            collect(&mut record, rest, limits)?;
        }
    }
}

/// Opens the file of `cursor` at `Cursor::offset` after it proves that the position is the same.
fn open_at(cursor: &Cursor, budget: &mut Budget) -> Result<File, TailStop> {
    let mut file = File::open(&cursor.path)?;
    let metadata = file.metadata()?;
    if FileIdentity::from(&metadata) != cursor.identity {
        return Err(TailStop::Replaced);
    }
    if metadata.len() < cursor.offset {
        return Err(TailStop::Truncated);
    }
    if let PreviousByte::Byte(expected) = cursor.previous_byte {
        file.seek(SeekFrom::Start(cursor.offset.saturating_sub(1)))?;
        let mut byte = [0];
        match CountedReader::new(&file, budget).read(&mut byte) {
            Ok(0) => return Err(TailStop::Truncated),
            Ok(_) if byte[0] == expected => {},
            Ok(_) => return Err(TailStop::PositionLost),
            Err(error) => return Err(TailStop::after(cursor.clone(), error)),
        }
    }
    Ok(file)
}

/// Adds `part` to `record` only when the result is inside the limit.
fn collect(record: &mut Vec<u8>, part: &[u8], limits: RecordLimits) -> Result<(), TailStop> {
    if part.len() > limits.record_bytes - record.len() {
        return Err(TailStop::OversizedRecord);
    }
    record.extend_from_slice(part);
    Ok(())
}
