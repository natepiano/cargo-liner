//! A session index that a later journal record cannot bring up to date.

/// Remove the journal position from saved index bytes.
///
/// Readers apply the journal records after the saved position. An index without a position keeps
/// its selections until the next publication.
pub(super) fn without_journal_position(index: &[u8]) -> Option<Vec<u8>> {
    let mut index: serde_json::Value = serde_json::from_slice(index).ok()?;
    index.as_object_mut()?.remove("journal_position")?;
    serde_json::to_vec(&index).ok()
}
