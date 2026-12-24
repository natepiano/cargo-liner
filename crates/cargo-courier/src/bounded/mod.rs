//! Reads with a fixed limit that debit the `Budget` of an attempt.

mod constants;
mod file_tail;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod file_tail_tests;
mod frame;
mod json_shape;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod json_shape_tests;

use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;

use self::constants::CHUNK_BYTES;
use crate::budget::AllowanceError;
use crate::budget::Budget;
use crate::budget::DeadlineError;

/// Why a bounded read stopped.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadError {
    #[error("the input is larger than its limit")]
    TooLarge,
    #[error(transparent)]
    Allowance(#[from] AllowanceError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
    #[error(transparent)]
    Io(#[from] Error),
}

/// Debits `Budget::reads` for each read and checks `Budget::deadline` before it.
struct CountedReader<'budget, R> {
    reader: R,
    budget: &'budget mut Budget,
}

impl<'budget, R: Read> CountedReader<'budget, R> {
    const fn new(reader: R, budget: &'budget mut Budget) -> Self { Self { reader, budget } }

    /// Reads at most the bytes that `ReadAllowance` still has. `0` is the end of the input.
    ///
    /// An input that ends exactly at the allowance gives an `AllowanceError`, because only one more
    /// read shows its end.
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, ReadError> {
        loop {
            self.budget.deadline.remaining()?;
            let reads = &mut self.budget.reads;
            // With no byte left, the reservation of one byte gives the `AllowanceError`.
            let length = usize::try_from(reads.remaining())
                .unwrap_or(usize::MAX)
                .max(1)
                .min(buffer.len());
            let reservation = reads.reserve(length as u64)?;
            let result = self.reader.read(&mut buffer[..length]);
            reads.settle(
                reservation,
                result.as_ref().map_or(0, |count| *count as u64),
            );
            match result {
                Err(error) if error.kind() == ErrorKind::Interrupted => {},
                result => return Ok(result?),
            }
        }
    }
}

/// Reads the whole input. It holds at most `cap` bytes and reads at most one byte more, which
/// shows that the input is too large.
#[cfg_attr(
    not(any(test, target_os = "linux")),
    expect(dead_code, reason = "first user on macOS: the mailbox files")
)]
pub(crate) fn read_capped(
    reader: impl Read,
    cap: usize,
    budget: &mut Budget,
) -> Result<Vec<u8>, ReadError> {
    let mut reader = CountedReader::new(reader, budget);
    let mut chunk = [0; CHUNK_BYTES];
    let mut bytes = Vec::new();
    loop {
        let free = cap - bytes.len();
        let count = reader.read(&mut chunk[..CHUNK_BYTES.min(free.saturating_add(1))])?;
        if count == 0 {
            return Ok(bytes);
        }
        if count > free {
            return Err(ReadError::TooLarge);
        }
        if bytes.capacity() - bytes.len() < count {
            // `Vec` can grow above `cap` when it selects its own capacity.
            bytes.reserve_exact(bytes.len().max(count).min(free));
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io;
    use std::io::Read;
    use std::time::Duration;

    use super::CHUNK_BYTES;
    use super::ReadError;
    use super::read_capped;
    use crate::budget::Budget;
    use crate::budget::Deadline;
    use crate::budget::ReadAllowance;

    fn budget(bytes: u64, limit: Duration) -> Budget {
        Budget {
            reads:    ReadAllowance::new(bytes),
            deadline: Deadline::after(limit),
        }
    }

    fn input(bytes: usize) -> impl Read { io::repeat(b'a').take(bytes as u64) }

    #[test]
    fn a_capped_read_holds_no_more_than_its_cap() {
        let cap = 3 * CHUNK_BYTES + 5;
        for length in [0, 1, CHUNK_BYTES, cap] {
            let mut budget = budget(u64::MAX, Duration::from_secs(60));
            let bytes = read_capped(input(length), cap, &mut budget).unwrap();
            assert_eq!(bytes.len(), length);
            assert!(bytes.capacity() <= cap);
            assert_eq!(budget.reads.used(), length as u64);
        }

        let mut budget = budget(u64::MAX, Duration::from_secs(60));
        let error = read_capped(input(usize::MAX), cap, &mut budget).unwrap_err();
        assert!(matches!(error, ReadError::TooLarge));
        assert_eq!(budget.reads.used(), cap as u64 + 1);
    }

    #[test]
    fn an_input_that_ends_at_the_allowance_is_an_error() {
        let mut exact = budget(10, Duration::from_secs(60));
        let error = read_capped(input(10), 100, &mut exact).unwrap_err();
        assert!(matches!(error, ReadError::Allowance(_)));
        assert_eq!(exact.reads.used(), 10);

        let mut larger = budget(11, Duration::from_secs(60));
        assert_eq!(read_capped(input(10), 100, &mut larger).unwrap().len(), 10);
        assert_eq!(larger.reads.used(), 10);
    }

    #[test]
    fn a_read_stops_at_the_allowance_and_at_the_deadline() {
        let mut small = budget(10, Duration::from_secs(60));
        let error = read_capped(input(11), 100, &mut small).unwrap_err();
        assert!(matches!(error, ReadError::Allowance(_)));
        assert_eq!(small.reads.used(), 10);

        let mut late = budget(10, Duration::ZERO);
        let error = read_capped(input(1), 100, &mut late).unwrap_err();
        assert!(matches!(error, ReadError::Deadline(_)));
        assert_eq!(late.reads.used(), 0);
    }
}
