//! A staff record and the parts of its index for the tests.

use super::format;
use super::format::ByteRange;
use super::format::Header;
use super::format::RecordVersion;
use super::key::IndexKey;
use crate::routing::constants::HEADER_BYTES;
use crate::routing::staff_row::StaffRow;

/// The time of the last change of each record.
pub(super) const MODIFIED: u64 = 7;
pub(super) const RECORD: &str = r#"{ "other": [1, {"rows": []}], "rows": [
        {"id": "s00000000001", "kind": "unit", "name": "Éa", "former_names": ["old", "éA"],
         "current_session": "c-1", "duties": ["old"], "extra": {"id": 1}},
        {"id": "s00000000002", "kind": "worker", "name": "OLD", "current_session": "", "parent": null}
    ], "schema": 2 }"#;

pub(super) const fn version(record: &str) -> RecordVersion {
    RecordVersion {
        bytes:       record.len() as u64,
        modified_ns: MODIFIED,
    }
}

/// The header of `index`, which is the index of `record`.
pub(super) fn header(index: &[u8], record: &str) -> Header {
    Header::read(&index[..HEADER_BYTES], version(record)).unwrap()
}

/// The rows of `record` that `key` finds through `index`.
pub(super) fn found(index: &[u8], record: &str, key: &IndexKey) -> Vec<StaffRow> {
    format::rows_in(part(index, header(index, record).block(key)), key)
        .unwrap()
        .into_iter()
        .map(|range| serde_json::from_slice(part(record.as_bytes(), range)).unwrap())
        .collect()
}

pub(super) fn part(bytes: &[u8], range: ByteRange) -> &[u8] {
    let start = usize::try_from(range.offset).unwrap();
    &bytes[start..start + usize::try_from(range.length).unwrap()]
}
