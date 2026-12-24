//! The read of an input that can be larger than a limit.

use std::io;
use std::io::Read;

/// The result of a read with a limit.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LimitedRead {
    Complete(Vec<u8>),
    /// The input has more bytes than the limit.
    TooLarge,
}

impl LimitedRead {
    /// Reads at most `limit` bytes and one more, which shows that the input is too large.
    pub(crate) fn read(reader: impl Read, limit: u64) -> io::Result<Self> {
        let mut bytes = Vec::new();
        reader
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)?;
        Ok(if bytes.len() as u64 > limit {
            Self::TooLarge
        } else {
            Self::Complete(bytes)
        })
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

    use super::LimitedRead;

    #[test]
    fn a_read_stops_one_byte_after_its_limit() {
        for (length, expected) in [
            (0, LimitedRead::Complete(Vec::new())),
            (3, LimitedRead::Complete(b"aaa".to_vec())),
            (4, LimitedRead::TooLarge),
        ] {
            let input = io::repeat(b'a').take(length);
            assert_eq!(LimitedRead::read(input, 3).unwrap(), expected, "{length}");
        }
        let mut endless = io::repeat(b'a').take(u64::MAX);
        assert_eq!(
            LimitedRead::read(&mut endless, 3).unwrap(),
            LimitedRead::TooLarge
        );
        assert_eq!(endless.limit(), u64::MAX - 4);
    }
}
