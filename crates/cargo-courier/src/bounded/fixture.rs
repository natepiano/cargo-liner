//! The budget of the tests that read with a limit.

use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::budget::tests;

/// A budget of `bytes` with a deadline that no test uses up.
pub(crate) fn budget(bytes: u64) -> Budget {
    Budget {
        reads: ReadAllowance::new(bytes),
        ..tests::ample()
    }
}
