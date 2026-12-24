//! The check of a length that a peer declares before its payload.

use super::ReadError;

/// Refuses a declared length above `cap`. Call it before the first read of the payload.
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the Claude route"))]
fn check_length(declared: u64, cap: u64) -> Result<usize, ReadError> {
    if declared > cap {
        return Err(ReadError::TooLarge);
    }
    usize::try_from(declared).map_err(|_| ReadError::TooLarge)
}

#[cfg(test)]
mod tests {
    use super::ReadError;
    use super::check_length;

    #[test]
    fn a_declared_length_stops_above_the_cap() {
        assert!(matches!(check_length(0, 10), Ok(0)));
        assert!(matches!(check_length(10, 10), Ok(10)));
        assert!(matches!(check_length(11, 10), Err(ReadError::TooLarge)));
        assert!(matches!(
            check_length(1_260_000_000, 65_536),
            Err(ReadError::TooLarge)
        ));
    }
}
