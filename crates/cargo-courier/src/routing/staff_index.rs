//! The file that gives the rows of one key without a read of the whole staff record.
//!
//! The header has a fixed length and names each block. A block is JSON lines, one line for each
//! key. A key selects its block with its checksum.

use std::collections::BTreeMap;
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
use serde_json::Error;
use serde_json::value::RawValue;
use sha2::Digest;
use sha2::Sha256;

use super::constants::BLOCK_BYTES;
use super::constants::FEWEST_BLOCKS;
use super::constants::HEADER_BYTES;
use super::constants::INDEX_FILE;
use super::constants::LAYOUT;
use super::constants::MOST_BLOCKS;
use super::constants::ROW_BYTES;
use super::constants::ROW_LIMITS;
use super::constants::ROWS_PER_KEY;
use super::constants::SPLIT_BYTES;
use super::error::RoutingError;
use super::staff_row::StaffRow;
use crate::address::Address;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::identity::NativeId;

/// One text that finds staff rows. The order of the kinds is the order in a block.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "key", rename_all = "snake_case")]
pub(super) enum IndexKey {
    /// A current or former name in lower case.
    Name(String),
    Id(String),
    /// The ID of the current conversation without its family.
    Session(String),
    Duty(String),
}

impl From<&Address> for IndexKey {
    fn from(address: &Address) -> Self {
        match address {
            Address::Name(name) => Self::Name(name.to_lowercase()),
            Address::Staff(staff_id) => Self::Id(staff_id.to_string()),
            Address::Conversation(native_id) => Self::from(native_id),
        }
    }
}

impl From<&NativeId> for IndexKey {
    fn from(native_id: &NativeId) -> Self {
        let (NativeId::Claude(id) | NativeId::Codex(id)) = native_id;
        Self::Session(id.clone())
    }
}

impl IndexKey {
    /// Each key of one row, one time.
    fn of_row(row: &StaffRow) -> impl Iterator<Item = Self> {
        let names = row.former_names.iter().chain([&row.name]);
        let session = (!row.current_session.is_empty()).then_some(&row.current_session);
        let mut keys: Vec<_> = names
            .map(|name| Self::Name(name.to_lowercase()))
            .chain([Self::Id(row.id.to_string())])
            .chain(session.cloned().map(Self::Session))
            .chain(row.duties.iter().cloned().map(Self::Duty))
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys.into_iter()
    }

    fn finds(&self, row: &StaffRow) -> bool { Self::of_row(row).any(|key| key == *self) }

    /// The place of the block of this key in an index of `blocks` blocks.
    fn block(&self, blocks: usize) -> usize {
        let (Self::Name(text) | Self::Id(text) | Self::Session(text) | Self::Duty(text)) = self;
        usize::from(Sha256::digest(text)[0]) % blocks
    }
}

/// A part of a file: the offset and the length in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ByteRange(u64, u64);

/// The state of the staff record at the time of the build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Source {
    bytes:                  u64,
    pub(super) modified_ns: u64,
}

impl Source {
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
struct Header {
    layout: u64,
    source: Source,
    blocks: Vec<ByteRange>,
}

impl Header {
    /// Reads the first `HEADER_BYTES` of the index. A header of another record is stale, and so is
    /// a header with a number of blocks that no build selects.
    fn read(text: &[u8], source: Source) -> Result<Self, RoutingError> {
        serde_json::from_slice(text)
            .ok()
            .filter(|header: &Self| {
                let blocks = header.blocks.len();
                header.layout == LAYOUT
                    && header.source == source
                    && blocks.is_power_of_two()
                    && (FEWEST_BLOCKS..=MOST_BLOCKS).contains(&blocks)
            })
            .ok_or(RoutingError::StaleIndex)
    }

    fn block(&self, key: &IndexKey) -> ByteRange { self.blocks[key.block(self.blocks.len())] }
}

/// One line of a block.
#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    key:  IndexKey,
    rows: Vec<ByteRange>,
}

/// The rows of `key`.
fn rows_in(block: &[u8], key: &IndexKey) -> Result<Vec<ByteRange>, RoutingError> {
    for entry in Deserializer::from_slice(block).into_iter::<Entry>() {
        let entry = entry.map_err(|_| RoutingError::StaleIndex)?;
        if entry.key == *key {
            return Ok(entry.rows);
        }
    }
    Ok(Vec::new())
}

/// The rows of the staff record `path` that `key` finds. The index is in the same folder.
pub(super) fn lookup(
    path: &Path,
    key: &IndexKey,
    budget: &mut Budget,
) -> Result<Vec<StaffRow>, RoutingError> {
    let record = File::open(path).map_err(|error| RoutingError::Record(error.into()))?;
    let source = Source::of(&record).map_err(|error| RoutingError::Record(error.into()))?;
    let index = match File::open(path.with_file_name(INDEX_FILE)) {
        Ok(index) => index,
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(RoutingError::NoIndex),
        Err(error) => return Err(RoutingError::Index(error.into())),
    };
    let start = ByteRange(0, HEADER_BYTES as u64);
    let header = read_part(&index, start, HEADER_BYTES, RoutingError::Index, budget)?;
    let range = Header::read(&header, source)?.block(key);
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
    ByteRange(offset, length): ByteRange,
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

fn parse_row(text: &[u8]) -> Result<StaffRow, JsonError> { json_shape::parse(text, ROW_LIMITS) }

/// The staff record with the exact text of each row.
#[derive(Deserialize)]
struct Record<'text> {
    #[serde(borrow)]
    rows: Vec<&'text RawValue>,
}

/// Why no index was made. The old index stays.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BuildError {
    #[error("the staff record: {0}")]
    Record(Error),
    #[error("row {number} of the staff record: {error}")]
    Row { number: usize, error: JsonError },
    #[error("the index: {0}")]
    Index(#[from] Error),
    #[error("a block of the index is larger than {BLOCK_BYTES} bytes")]
    BlockTooLarge,
}

/// Makes the index of the staff record `text`.
pub(super) fn build(text: &str, modified_ns: u64) -> Result<Vec<u8>, BuildError> {
    let record: Record<'_> = serde_json::from_str(text).map_err(BuildError::Record)?;
    let mut keys = BTreeMap::<IndexKey, Vec<ByteRange>>::new();
    for (number, raw) in (1..).zip(record.rows) {
        let row =
            parse_row(raw.get().as_bytes()).map_err(|error| BuildError::Row { number, error })?;
        // `raw` borrows from `text`, so the distance of the addresses is the offset.
        let offset = raw.get().as_ptr().addr() - text.as_ptr().addr();
        for key in IndexKey::of_row(&row) {
            let rows = keys.entry(key).or_default();
            if rows.len() < ROWS_PER_KEY {
                rows.push(ByteRange(offset as u64, raw.get().len() as u64));
            }
        }
    }
    let entries: Vec<_> = keys
        .into_iter()
        .map(|(key, rows)| Entry { key, rows })
        .collect();
    let blocks = split(&entries)?;

    let mut next = HEADER_BYTES as u64;
    let header = Header {
        layout: LAYOUT,
        source: Source {
            bytes: text.len() as u64,
            modified_ns,
        },
        blocks: blocks
            .iter()
            .map(|block| {
                let range = ByteRange(next, block.len() as u64);
                next += range.1;
                range
            })
            .collect(),
    };
    let mut index = serde_json::to_vec(&header)?;
    index.resize(HEADER_BYTES, b' ');
    index.extend(blocks.into_iter().flatten());
    Ok(index)
}

/// Writes the entries to blocks. The number of blocks doubles while a block is above
/// `SPLIT_BYTES`, up to `MOST_BLOCKS`.
fn split(entries: &[Entry]) -> Result<Vec<Vec<u8>>, BuildError> {
    let mut count = FEWEST_BLOCKS;
    loop {
        let mut blocks = vec![Vec::new(); count];
        for entry in entries {
            let block = &mut blocks[entry.key.block(count)];
            serde_json::to_writer(&mut *block, entry)?;
            block.push(b'\n');
        }
        let largest = blocks.iter().map(Vec::len).max().unwrap_or_default();
        if largest > SPLIT_BYTES && count < MOST_BLOCKS {
            count *= 2;
        } else if largest > BLOCK_BYTES {
            return Err(BuildError::BlockTooLarge);
        } else {
            return Ok(blocks);
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use serde_json::Value;
    use serde_json::json;

    use super::BuildError;
    use super::ByteRange;
    use super::FEWEST_BLOCKS;
    use super::HEADER_BYTES;
    use super::Header;
    use super::IndexKey;
    use super::JsonError;
    use super::MOST_BLOCKS;
    use super::ROW_BYTES;
    use super::ROWS_PER_KEY;
    use super::RoutingError;
    use super::SPLIT_BYTES;
    use super::Source;
    use super::StaffRow;
    use super::build;
    use super::rows_in;

    const RECORD: &str = r#"{ "other": [1, {"rows": []}], "rows": [
        {"id": "s00000000001", "kind": "unit", "name": "Éa", "former_names": ["old", "éA"],
         "current_session": "c-1", "duties": ["old"], "extra": {"id": 1}},
        {"id": "s00000000002", "kind": "worker", "name": "OLD", "current_session": "", "parent": null}
    ], "schema": 2 }"#;

    fn part(bytes: &[u8], range: ByteRange) -> &[u8] {
        let start = usize::try_from(range.0).unwrap();
        &bytes[start..start + usize::try_from(range.1).unwrap()]
    }

    fn found(record: &str, key: &IndexKey) -> Vec<StaffRow> {
        let index = build(record, 7).unwrap();
        let source = Source {
            bytes:       record.len() as u64,
            modified_ns: 7,
        };
        let header = Header::read(&index[..HEADER_BYTES], source).unwrap();
        rows_in(part(&index, header.block(key)), key)
            .unwrap()
            .into_iter()
            .map(|range| serde_json::from_slice(part(record.as_bytes(), range)).unwrap())
            .collect()
    }

    #[test]
    fn each_key_gives_its_rows() {
        let one = "s00000000001";
        let two = "s00000000002";
        for (key, ids) in [
            (IndexKey::Name("éa".to_owned()), &[one][..]),
            (IndexKey::Name("old".to_owned()), &[one, two]),
            (IndexKey::Id(two.to_owned()), &[two]),
            (IndexKey::Session("c-1".to_owned()), &[one]),
            (IndexKey::Session(String::new()), &[]),
            (IndexKey::Duty("old".to_owned()), &[one]),
            (IndexKey::Name(one.to_owned()), &[]),
        ] {
            let rows = found(RECORD, &key);
            assert!(rows.iter().all(|row| key.finds(row)));
            let found: Vec<_> = rows.iter().map(|row| row.id.to_string()).collect();
            assert_eq!(found, ids, "{key:?}");
        }
    }

    #[test]
    fn a_key_of_many_rows_gives_the_first_rows() {
        let rows: Vec<_> = (0..20)
            .map(|number| format!(r#"{{"id":"s{number:011}","kind":"worker","name":"impl"}}"#))
            .collect();
        let record = format!(r#"{{"rows":[{}]}}"#, rows.join(","));
        let rows = found(&record, &IndexKey::Name("impl".to_owned()));
        assert_eq!(rows.len(), ROWS_PER_KEY);
        assert_eq!(rows[1].id.to_string(), "s00000000001");
    }

    #[test]
    fn a_large_record_gets_more_blocks() {
        let rows: Vec<_> = (0..6_000)
            .map(|number| {
                json!({
                    "id": format!("s{number:011}"),
                    "kind": "session",
                    "name": format!("member-{number}"),
                    "current_session": format!("00000000-0000-4000-8000-{number:012}"),
                })
            })
            .collect();
        let record = json!({ "rows": rows }).to_string();
        let index = build(&record, 7).unwrap();
        let source = Source {
            bytes:       record.len() as u64,
            modified_ns: 7,
        };
        let header = Header::read(&index[..HEADER_BYTES], source).unwrap();
        assert!(header.blocks.len() > FEWEST_BLOCKS);
        for block in &header.blocks {
            assert!(block.1 <= SPLIT_BYTES as u64, "{block:?}");
        }
        for number in (0..rows.len()).step_by(500) {
            let id = format!("s{number:011}");
            for key in [
                IndexKey::Id(id.clone()),
                IndexKey::Name(format!("member-{number}")),
                IndexKey::Session(format!("00000000-0000-4000-8000-{number:012}")),
            ] {
                let ranges = rows_in(part(&index, header.block(&key)), &key).unwrap();
                assert_eq!(ranges.len(), 1, "{key:?}");
                let row: StaffRow =
                    serde_json::from_slice(part(record.as_bytes(), ranges[0])).unwrap();
                assert_eq!(row.id.to_string(), id);
            }
        }
    }

    #[test]
    fn a_header_with_another_number_of_blocks_is_stale() {
        let index = build(RECORD, 7).unwrap();
        let source = Source {
            bytes:       RECORD.len() as u64,
            modified_ns: 7,
        };
        let mut header: Value = serde_json::from_slice(&index[..HEADER_BYTES]).unwrap();
        for (count, fits) in [
            (0, false),
            (FEWEST_BLOCKS / 2, false),
            (FEWEST_BLOCKS + 1, false),
            (FEWEST_BLOCKS * 2, true),
            (MOST_BLOCKS * 2, false),
        ] {
            header["blocks"] = json!(vec![(HEADER_BYTES, 0); count]);
            let read = Header::read(header.to_string().as_bytes(), source);
            assert_eq!(read.is_ok(), fits, "{count}");
        }
    }

    #[test]
    fn a_header_of_another_record_is_stale() {
        let index = build(RECORD, 7).unwrap();
        let bytes = RECORD.len() as u64;
        for (text, bytes, modified_ns) in [
            (&index[..HEADER_BYTES], bytes + 1, 7),
            (&index[..HEADER_BYTES], bytes, 8),
            (&index[..40], bytes, 7),
            (b"", bytes, 7),
        ] {
            assert!(matches!(
                Header::read(text, Source { bytes, modified_ns }),
                Err(RoutingError::StaleIndex)
            ));
        }
        assert!(matches!(
            rows_in(b"{\"key\":", &IndexKey::Name("old".to_owned())),
            Err(RoutingError::StaleIndex)
        ));
    }

    #[test]
    fn a_row_that_cannot_be_read_stops_the_build() {
        let record = RECORD.replace("s00000000002", "../staff");
        assert!(matches!(
            build(&record, 7),
            Err(BuildError::Row { number: 2, .. })
        ));
        assert!(matches!(build("{}", 7), Err(BuildError::Record(_))));
        let long = RECORD.replace("Éa", &"a".repeat(ROW_BYTES));
        assert!(matches!(
            build(&long, 7),
            Err(BuildError::Row {
                number: 1,
                error:  JsonError::TooLarge,
            })
        ));
    }
}
