//! The records that a program adds to the end of a file.

use std::fs::File;
use std::fs::Metadata;
use std::io::Error;
use std::io::Seek;
use std::io::SeekFrom;
use std::num::NonZeroU64;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::capped_read::CountedReadError;
use super::capped_read::CountedReader;
use super::constants::CHUNK_BYTES;
use super::constants::COMPRESSED_MARK_BYTES;
use super::constants::COMPRESSED_MARKS;
use super::constants::RECORD_END;
use crate::budget::Budget;
use crate::support::regular_file;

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

/// The place of a `Cursor` in its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Position {
    StartOfFile,
    /// `byte` is the last byte before `offset`.
    After {
        offset: NonZeroU64,
        byte:   u8,
    },
}

impl Position {
    const fn offset(self) -> u64 {
        match self {
            Self::StartOfFile => 0,
            Self::After { offset, .. } => offset.get(),
        }
    }

    /// The position after `bytes`, which start at this position.
    const fn advance(self, bytes: &[u8]) -> Self {
        let offset = NonZeroU64::new(self.offset() + bytes.len() as u64);
        match (offset, bytes.last()) {
            (Some(offset), Some(byte)) => Self::After {
                offset,
                byte: *byte,
            },
            _ => self,
        }
    }
}

/// A position in one file. Of the bytes before it, `read_records` reads only the last one again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cursor {
    path:     PathBuf,
    identity: FileIdentity,
    position: Position,
}

impl Cursor {
    /// The bytes that the reader checks before the tail.
    pub(crate) const fn check_bytes(&self) -> u64 {
        match self.position {
            Position::StartOfFile => 0,
            Position::After { .. } => 1,
        }
    }

    /// Whether the open file has the device and inode of this cursor.
    #[cfg(target_os = "linux")]
    pub(crate) fn identifies(&self, metadata: &Metadata) -> bool {
        self.identity == FileIdentity::from(metadata)
    }
}

/// The limits of the records that `read_records` holds in memory.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RecordLimits {
    /// The `ReadAllowance` of each call must have at least `record_bytes + 2` bytes: the byte
    /// before the `Cursor`, the record and its `RECORD_END`. With fewer bytes, a complete record
    /// inside this limit can stop each call at the same `Cursor`. Calculate this limit from the
    /// allowance.
    pub(crate) record_bytes: usize,
}

/// The answer of the caller after each record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Visit {
    Continue,
    Stop,
}

/// Why `cursor_at_end` or `cursor_before_end` gave no `Cursor`.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TailError {
    #[error("the file became shorter during the read")]
    Truncated,
    #[error("the file is compressed")]
    Compressed,
    #[error(transparent)]
    Read(#[from] CountedReadError),
}

/// Why `read_records` stopped before the end of the file.
///
/// The next call continues at the `Cursor` in a variant. The `Cursor` is after the last record that
/// the caller got or that the call skipped, or inside a record that the next call skips.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TailStop {
    #[error("another file is at the path")]
    Replaced,
    #[error("the file is shorter than the saved position")]
    Truncated,
    #[error("the byte before the saved position changed")]
    PositionLost,
    #[error("the file is compressed")]
    Compressed,
    #[error("a record is larger than its limit")]
    OversizedRecord(Cursor),
    #[error("the attempt has no byte left to read")]
    Allowance(Cursor),
    #[error("the deadline passed")]
    Deadline(Cursor),
    #[error(transparent)]
    Io(#[from] Error),
}

impl TailStop {
    fn after(cursor: Cursor, error: CountedReadError) -> Self {
        match error {
            CountedReadError::Allowance(_) => Self::Allowance(cursor),
            CountedReadError::Deadline(_) => Self::Deadline(cursor),
            CountedReadError::Io(error) => Self::Io(error),
        }
    }
}

/// What `read_records` does with the bytes before the next `RECORD_END`.
enum Progress {
    /// The `Cursor` was inside a record, and the rest of that record is not used.
    Skip,
    Collect,
}

/// The position after the last byte of the file. It reads the first bytes, which show whether the
/// file is compressed, and the last byte.
pub(crate) fn cursor_at_end(path: &Path, budget: &mut Budget) -> Result<Cursor, TailError> {
    cursor_before_end(path, 0, budget)
}

/// Starts at most `bytes` before the end. Rejects compressed files even for a short tail.
pub(crate) fn cursor_before_end(
    path: &Path,
    bytes: u64,
    budget: &mut Budget,
) -> Result<Cursor, TailError> {
    let mut file = regular_file::open(path).map_err(CountedReadError::from)?;
    let metadata = file.metadata().map_err(CountedReadError::from)?;
    if metadata.len() != 0 {
        let mut start = [0; COMPRESSED_MARK_BYTES];
        let count = CountedReader::new(&file, budget).read(&mut start)?;
        if is_compressed(&start[..count]) {
            return Err(TailError::Compressed);
        }
    }
    let position = match NonZeroU64::new(metadata.len().saturating_sub(bytes)) {
        None => Position::StartOfFile,
        Some(offset) => {
            file.seek(SeekFrom::Start(offset.get() - 1))
                .map_err(CountedReadError::from)?;
            let mut byte = [0];
            if CountedReader::new(file, budget).read(&mut byte)? == 0 {
                return Err(TailError::Truncated);
            }
            Position::After {
                offset,
                byte: byte[0],
            }
        },
    };
    Ok(Cursor {
        path: path.to_owned(),
        identity: FileIdentity::from(&metadata),
        position,
    })
}

/// Gives each complete record after `cursor` to `visit`, without its line end.
///
/// The returned `Cursor` is after the last complete record. A record with no line end yet stays
/// for the next call. When `cursor` is inside a record, the rest of that record is skipped, and the
/// returned `Cursor` can be inside it.
///
/// Only a read from the start of the file detects compression.
/// Both `cursor_at_end` and `cursor_before_end` reject compressed files.
pub(crate) fn read_records(
    cursor: &Cursor,
    limits: RecordLimits,
    budget: &mut Budget,
    mut visit: impl FnMut(&[u8]) -> Visit,
) -> Result<Cursor, TailStop> {
    let mut reader = CountedReader::new(open_at(cursor, budget)?, budget);
    let mut progress = match cursor.position {
        Position::StartOfFile
        | Position::After {
            byte: RECORD_END, ..
        } => Progress::Collect,
        Position::After { .. } => Progress::Skip,
    };
    let mut cursor = cursor.clone();
    let mut position = cursor.position;
    let mut record = Vec::new();
    let mut chunk = [0; CHUNK_BYTES];
    loop {
        let count = match reader.read(&mut chunk) {
            Ok(0) => return Ok(cursor),
            Ok(count) => count,
            Err(error) => return Err(TailStop::after(cursor, error)),
        };
        let bytes = &chunk[..count];
        if position == Position::StartOfFile && is_compressed(bytes) {
            return Err(TailStop::Compressed);
        }
        for piece in bytes.split_inclusive(|byte| *byte == RECORD_END) {
            let part = piece.strip_suffix(&[RECORD_END]).unwrap_or(piece);
            let start = position;
            position = start.advance(piece);
            match progress {
                Progress::Skip => {
                    cursor.position = position;
                    if piece.ends_with(&[RECORD_END]) {
                        progress = Progress::Collect;
                    }
                },
                Progress::Collect => {
                    if part.len() > limits.record_bytes - record.len() {
                        // The position is before the line end, so the next call skips the rest.
                        cursor.position = start.advance(part);
                        return Err(TailStop::OversizedRecord(cursor));
                    }
                    record.extend_from_slice(part);
                    if piece.ends_with(&[RECORD_END]) {
                        cursor.position = position;
                        let answer = visit(&record);
                        record.clear();
                        if answer == Visit::Stop {
                            return Ok(cursor);
                        }
                    }
                },
            }
        }
    }
}

/// Opens the file of `cursor` at `Cursor::position` after it proves that the position is the same.
fn open_at(cursor: &Cursor, budget: &mut Budget) -> Result<File, TailStop> {
    let mut file = regular_file::open(&cursor.path)?;
    let metadata = file.metadata()?;
    if FileIdentity::from(&metadata) != cursor.identity {
        return Err(TailStop::Replaced);
    }
    if metadata.len() < cursor.position.offset() {
        return Err(TailStop::Truncated);
    }
    if let Position::After {
        offset,
        byte: expected,
    } = cursor.position
    {
        file.seek(SeekFrom::Start(offset.get() - 1))?;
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

/// Whether the first bytes of a file are one of `COMPRESSED_MARKS`.
fn is_compressed(start: &[u8]) -> bool {
    COMPRESSED_MARKS.iter().any(|mark| start.starts_with(mark))
}
