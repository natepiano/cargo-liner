//! The file that gives the rows of one key without a read of the whole staff record.

mod build;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod fixture;
mod format;
mod key;

pub(super) use build::IndexError;
pub(super) use build::write_index;
pub(super) use format::lookup;
pub(super) use key::IndexKey;
