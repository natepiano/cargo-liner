//! Limits for receipt checks of both agent families.

// receipt
/// A read needs the byte before the cursor and the line end.
pub(super) const ALLOWANCE_BESIDE_RECORD: u64 = 2;
/// The quotes around a text in JSON.
pub(super) const JSON_QUOTES: u64 = 2;
