//! How the journal ends.

/// What the last bytes of a journal are.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ledger) enum JournalEnding {
    /// The journal is empty, or it ends with a complete record.
    CompleteRecord,
    /// Bytes follow the final newline. No replay includes them.
    IncompleteRecord,
}
