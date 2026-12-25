//! The budget of the tests that read with a limit.

use super::constants::COMPRESSED_MARKS;
use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::budget::tests;

/// The start of a compressed file.
pub(crate) const COMPRESSED_MARK: &[u8] = COMPRESSED_MARKS[0];

/// A budget of `bytes` with a deadline that no test uses up.
pub(crate) fn budget(bytes: u64) -> Budget {
    Budget {
        reads: ReadAllowance::new(bytes),
        ..tests::ample()
    }
}
