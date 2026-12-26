//! The read of an input that has a size limit, and the count of its bytes.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use super::constants::CHUNK_BYTES;
use crate::budget::AllowanceError;
use crate::budget::Budget;
use crate::budget::DeadlineError;

/// The bytes that this process read. An inner and an outer `ReadAllowance` can both settle one
/// byte, so an allowance cannot give this count.
static READ_BYTES: AtomicU64 = AtomicU64::new(0);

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

/// Why `CountedReader::read` gave no bytes. It has no size limit, so it never finds an input that
/// is too large.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CountedReadError {
    #[error(transparent)]
    Allowance(#[from] AllowanceError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
    #[error(transparent)]
    Io(#[from] Error),
}

impl From<CountedReadError> for ReadError {
    fn from(error: CountedReadError) -> Self {
        match error {
            CountedReadError::Allowance(error) => Self::Allowance(error),
            CountedReadError::Deadline(error) => Self::Deadline(error),
            CountedReadError::Io(error) => Self::Io(error),
        }
    }
}

/// Debits `Budget::reads` for each read and checks `Budget::deadline` before it.
pub(super) struct CountedReader<'budget, R> {
    reader: R,
    budget: &'budget mut Budget,
}

impl<'budget, R: Read> CountedReader<'budget, R> {
    pub(super) const fn new(reader: R, budget: &'budget mut Budget) -> Self {
        Self { reader, budget }
    }

    /// Reads at most the bytes that `ReadAllowance` still has. `0` is the end of the input.
    ///
    /// An input that ends exactly at the allowance gives an `AllowanceError`, because only one more
    /// read shows its end.
    pub(super) fn read(&mut self, buffer: &mut [u8]) -> Result<usize, CountedReadError> {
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
                result => {
                    let count = result?;
                    count_read(count);
                    return Ok(count);
                },
            }
        }
    }
}

/// Adds the bytes of one read to the count of this process. `CountedReader` does this for its own
/// reads. A reader that does not use it calls this function one time for each byte that it reads.
pub(crate) fn count_read(bytes: usize) { READ_BYTES.fetch_add(bytes as u64, Ordering::Relaxed); }

/// The bytes that this process read until now.
pub(crate) fn counted_reads() -> u64 { READ_BYTES.load(Ordering::Relaxed) }

/// Reads the whole input. It holds at most `cap` bytes and reads at most one byte more, which
/// shows that the input is too large.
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

/// Reads at most the first `length` bytes of an input. The allowance must have `length` bytes, and
/// only the bytes that the input gives stay debited.
pub(crate) fn read_start(
    reader: impl Read,
    length: u64,
    budget: &mut Budget,
) -> Result<Vec<u8>, ReadError> {
    budget.deadline.remaining()?;
    let reservation = budget.reads.reserve(length)?;
    let mut bytes = Vec::new();
    let result = reader.take(length).read_to_end(&mut bytes);
    budget.reads.settle(reservation, bytes.len() as u64);
    count_read(bytes.len());
    result?;
    Ok(bytes)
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
    use super::CountedReader;
    use super::ReadError;
    use super::read_capped;
    use crate::bounded::fixture;
    use crate::budget::Deadline;

    /// Other tests of this process can read at the same time, but not so many bytes.
    const INPUT_BYTES: usize = 16 * 1_024 * 1_024;

    fn input(bytes: usize) -> impl Read { io::repeat(b'a').take(bytes as u64) }

    #[test]
    fn a_capped_read_holds_no_more_than_its_cap() {
        let cap = 3 * CHUNK_BYTES + 5;
        for length in [0, 1, CHUNK_BYTES, cap] {
            let mut budget = fixture::budget(u64::MAX);
            let bytes = read_capped(input(length), cap, &mut budget).unwrap();
            assert_eq!(bytes.len(), length);
            assert!(bytes.capacity() <= cap);
            assert_eq!(budget.reads.used(), length as u64);
        }

        let mut budget = fixture::budget(u64::MAX);
        let error = read_capped(input(usize::MAX), cap, &mut budget).unwrap_err();
        assert!(matches!(error, ReadError::TooLarge));
        assert_eq!(budget.reads.used(), cap as u64 + 1);
    }

    #[test]
    fn the_count_has_each_read_one_time() {
        let before = super::counted_reads();
        let mut budget = fixture::budget(u64::MAX);
        let mut reader = CountedReader::new(input(INPUT_BYTES), &mut budget);
        let mut chunk = [0; CHUNK_BYTES];
        while reader.read(&mut chunk).unwrap() > 0 {}
        let middle = super::counted_reads();
        let expected = INPUT_BYTES as u64;
        let start = super::read_start(input(2 * INPUT_BYTES), expected, &mut budget).unwrap();
        assert_eq!(start.len(), INPUT_BYTES);

        for count in [middle - before, super::counted_reads() - middle] {
            assert!((expected..2 * expected).contains(&count), "{count}");
        }
    }

    #[test]
    fn an_input_that_ends_at_the_allowance_is_an_error() {
        let mut exact = fixture::budget(10);
        let error = read_capped(input(10), 100, &mut exact).unwrap_err();
        assert!(matches!(error, ReadError::Allowance(_)));
        assert_eq!(exact.reads.used(), 10);

        let mut larger = fixture::budget(11);
        assert_eq!(read_capped(input(10), 100, &mut larger).unwrap().len(), 10);
        assert_eq!(larger.reads.used(), 10);
    }

    #[test]
    fn a_read_stops_at_the_allowance_and_at_the_deadline() {
        let mut small = fixture::budget(10);
        let error = read_capped(input(11), 100, &mut small).unwrap_err();
        assert!(matches!(error, ReadError::Allowance(_)));
        assert_eq!(small.reads.used(), 10);

        let mut late = fixture::budget(10);
        late.deadline = Deadline::after(Duration::ZERO);
        let error = read_capped(input(1), 100, &mut late).unwrap_err();
        assert!(matches!(error, ReadError::Deadline(_)));
        assert_eq!(late.reads.used(), 0);
    }
}
