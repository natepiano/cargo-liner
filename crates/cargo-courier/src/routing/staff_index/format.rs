//! The form of the index file and its lookup.
//!
//! The header has a fixed length and names each block. A block is JSON lines, one line for each
//! key. A key selects its block with its checksum.

use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Deserializer;

use super::key::IndexKey;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::routing::constants::BLOCK_BYTES;
use crate::routing::constants::FEWEST_BLOCKS;
use crate::routing::constants::HEADER_BYTES;
use crate::routing::constants::HEADER_START;
use crate::routing::constants::INDEX_FILE;
use crate::routing::constants::LAYOUT;
use crate::routing::constants::MOST_BLOCKS;
use crate::routing::constants::ROW_BYTES;
use crate::routing::constants::ROW_LIMITS;
use crate::routing::error::RoutingError;
use crate::routing::staff_row::StaffRow;
use crate::support::regular_file;

/// A part of a file in bytes. The index has the two numbers as a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "(u64, u64)", into = "(u64, u64)")]
pub(super) struct ByteRange {
    pub(super) offset: u64,
    pub(super) length: u64,
}

impl From<(u64, u64)> for ByteRange {
    fn from((offset, length): (u64, u64)) -> Self { Self { offset, length } }
}

impl From<ByteRange> for (u64, u64) {
    fn from(range: ByteRange) -> Self { (range.offset, range.length) }
}

/// What tells one state of the staff record from another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RecordVersion {
    pub(super) bytes:       u64,
    pub(super) modified_ns: u64,
}

impl RecordVersion {
    pub(super) fn of(record: &File) -> io::Result<Self> {
        let metadata = record.metadata()?;
        let modified = metadata.modified()?;
        let since_epoch = modified
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        Ok(Self {
            bytes:       metadata.len(),
            modified_ns: u64::try_from(since_epoch.as_nanos()).map_err(io::Error::other)?,
        })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Header {
    layout:            u64,
    /// The staff record that the ranges of the rows fit.
    source:            RecordVersion,
    pub(super) blocks: Vec<ByteRange>,
}

impl Header {
    /// The header of an index whose blocks have the `lengths` and stand directly after it.
    pub(super) fn new(version: RecordVersion, lengths: impl Iterator<Item = usize>) -> Self {
        let mut next = HEADER_BYTES as u64;
        Self {
            layout: LAYOUT,
            source: version,
            blocks: lengths
                .map(|length| {
                    let range = ByteRange::from((next, length as u64));
                    next += range.length;
                    range
                })
                .collect(),
        }
    }

    /// Whether `text` is the header of any index, or a part that starts such a header. A build that
    /// stopped can leave each part, also the empty one.
    pub(super) fn is_begun(text: &[u8]) -> bool {
        let length = text.len().min(HEADER_START.len());
        text[..length] == HEADER_START[..length]
            && serde_json::from_slice::<Self>(text).map_or_else(|error| error.is_eof(), |_| true)
    }

    /// Reads the first `HEADER_BYTES` of the index. A header of another record is stale, and so is
    /// a header with a number of blocks that no build selects.
    pub(super) fn read(text: &[u8], version: RecordVersion) -> Result<Self, RoutingError> {
        serde_json::from_slice(text)
            .ok()
            .filter(|header: &Self| {
                let blocks = header.blocks.len();
                header.layout == LAYOUT
                    && header.source == version
                    && blocks.is_power_of_two()
                    && (FEWEST_BLOCKS..=MOST_BLOCKS).contains(&blocks)
            })
            .ok_or(RoutingError::StaleIndex)
    }

    pub(super) fn block(&self, key: &IndexKey) -> ByteRange {
        self.blocks[key.block(self.blocks.len())]
    }
}

/// One line of a block.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Entry {
    #[serde(flatten)]
    pub(super) key:  IndexKey,
    pub(super) rows: Vec<ByteRange>,
}

/// The rows of `key`.
pub(super) fn rows_in(block: &[u8], key: &IndexKey) -> Result<Vec<ByteRange>, RoutingError> {
    for entry in Deserializer::from_slice(block).into_iter::<Entry>() {
        let entry = entry.map_err(|_| RoutingError::StaleIndex)?;
        if entry.key == *key {
            return Ok(entry.rows);
        }
    }
    Ok(Vec::new())
}

/// The rows of the staff record `path` that `key` finds. The index is in the same folder.
pub(in crate::routing) fn lookup(
    path: &Path,
    key: &IndexKey,
    budget: &mut Budget,
) -> Result<Vec<StaffRow>, RoutingError> {
    let record = regular_file::open(path).map_err(|error| RoutingError::Record(error.into()))?;
    let version = RecordVersion::of(&record).map_err(|error| RoutingError::Record(error.into()))?;
    let index = match regular_file::open(&path.with_file_name(INDEX_FILE)) {
        Ok(index) => index,
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(RoutingError::NoIndex),
        Err(error) => return Err(RoutingError::Index(error.into())),
    };
    let start = ByteRange::from((0, HEADER_BYTES as u64));
    let header = read_part(&index, start, HEADER_BYTES, RoutingError::Index, budget)?;
    let range = Header::read(&header, version)?.block(key);
    let block = read_part(&index, range, BLOCK_BYTES, RoutingError::Index, budget)?;
    rows_in(&block, key)?
        .into_iter()
        .map(|range| {
            let text = read_part(&record, range, ROW_BYTES, RoutingError::Record, budget)?;
            parse_row(&text)
                .ok()
                .filter(|row| key.finds(row))
                .ok_or(RoutingError::StaleIndex)
        })
        .collect()
}

/// Reads `range` of `file`. A range that does not fit the file or `cap` is stale.
fn read_part(
    mut file: &File,
    ByteRange { offset, length }: ByteRange,
    cap: usize,
    unreadable: fn(ReadError) -> RoutingError,
    budget: &mut Budget,
) -> Result<Vec<u8>, RoutingError> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| unreadable(error.into()))?;
    match bounded::read_capped(file.take(length), cap, budget) {
        Ok(bytes) if bytes.len() as u64 == length => Ok(bytes),
        Ok(_) | Err(ReadError::TooLarge) => Err(RoutingError::StaleIndex),
        Err(error) => Err(unreadable(error)),
    }
}

pub(super) fn parse_row(text: &[u8]) -> Result<StaffRow, JsonError> {
    json_shape::parse(text, ROW_LIMITS)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::FEWEST_BLOCKS;
    use super::HEADER_BYTES;
    use super::Header;
    use super::INDEX_FILE;
    use super::IndexKey;
    use super::MOST_BLOCKS;
    use super::RecordVersion;
    use super::RoutingError;
    use super::lookup;
    use super::rows_in;
    use crate::budget::tests;
    use crate::routing::staff_index::build;
    use crate::routing::staff_index::fixture;
    use crate::routing::staff_index::fixture::MODIFIED;
    use crate::routing::staff_index::fixture::RECORD;

    /// The bytes of a header that ends inside its JSON text.
    const DAMAGED_BYTES: usize = 40;

    #[test]
    fn a_lookup_reads_only_regular_files() {
        let folder = TempDir::new().unwrap();
        let record = folder.path().join("staff.json");
        let key = IndexKey::Name("old".to_owned());
        fs::create_dir(&record).unwrap();
        assert_eq!(
            lookup(&record, &key, &mut tests::ample())
                .unwrap_err()
                .to_string(),
            "the staff record: the path is not a regular file"
        );

        fs::remove_dir(&record).unwrap();
        fs::write(&record, RECORD).unwrap();
        fs::create_dir(folder.path().join(INDEX_FILE)).unwrap();
        assert_eq!(
            lookup(&record, &key, &mut tests::ample())
                .unwrap_err()
                .to_string(),
            "the staff index: the path is not a regular file"
        );
    }

    #[test]
    fn a_header_with_another_number_of_blocks_is_stale() {
        let index = build::build(RECORD.as_bytes(), MODIFIED).unwrap();
        let mut header: Value = serde_json::from_slice(&index[..HEADER_BYTES]).unwrap();
        for (count, fits) in [
            (0, false),
            (FEWEST_BLOCKS / 2, false),
            (FEWEST_BLOCKS + 1, false),
            (FEWEST_BLOCKS * 2, true),
            (MOST_BLOCKS * 2, false),
        ] {
            header["blocks"] = json!(vec![(HEADER_BYTES, 0); count]);
            let read = Header::read(header.to_string().as_bytes(), fixture::version(RECORD));
            assert_eq!(read.is_ok(), fits, "{count}");
        }
    }

    #[test]
    fn each_part_of_a_header_from_its_start_is_begun() {
        let index = build::build(RECORD.as_bytes(), MODIFIED).unwrap();
        for length in 0..=HEADER_BYTES {
            assert!(Header::is_begun(&index[..length]), "{length}");
        }
        for text in ["text", "{}", r#"{"rows":["#, r#"{"layout":"a"}"#] {
            assert!(!Header::is_begun(text.as_bytes()), "{text}");
        }
    }

    #[test]
    fn a_header_of_another_record_is_stale() {
        let index = build::build(RECORD.as_bytes(), MODIFIED).unwrap();
        let bytes = RECORD.len() as u64;
        for (text, bytes, modified_ns) in [
            (&index[..HEADER_BYTES], bytes + 1, MODIFIED),
            (&index[..HEADER_BYTES], bytes, MODIFIED + 1),
            (&index[..DAMAGED_BYTES], bytes, MODIFIED),
            (b"", bytes, MODIFIED),
        ] {
            assert!(matches!(
                Header::read(text, RecordVersion { bytes, modified_ns }),
                Err(RoutingError::StaleIndex)
            ));
        }
        assert!(matches!(
            rows_in(b"{\"key\":", &IndexKey::Name("old".to_owned())),
            Err(RoutingError::StaleIndex)
        ));
    }
}
