//! One line of text between two machines.

use std::io::BufRead;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;

use super::constants::LINE_BYTES;
use super::constants::LINE_END;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;

/// Gives the bytes of one line. The end of the line is the end of this reader.
enum LineReader<'input, R> {
    InLine(&'input mut R),
    AfterLine,
}

impl<R: BufRead> Read for LineReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> IoResult<usize> {
        let Self::InLine(input) = self else {
            return Ok(0);
        };
        let available = input.fill_buf()?;
        let part = &available[..available.len().min(buffer.len())];
        let line_end = part.iter().position(|byte| *byte == LINE_END);
        let count = line_end.map_or(part.len(), |place| place + 1);
        buffer[..count].copy_from_slice(&part[..count]);
        input.consume(count);
        if line_end.is_some() {
            *self = Self::AfterLine;
        }
        Ok(count)
    }
}

/// Reads one line of at most `LINE_BYTES` and gives it without its end. The bytes after the line
/// stay in `input`.
pub(super) fn read_line(
    input: &mut impl BufRead,
    budget: &mut Budget,
) -> Result<Vec<u8>, ReadError> {
    let mut line = bounded::read_capped(LineReader::InLine(input), LINE_BYTES, budget)?;
    if line.pop() != Some(LINE_END) {
        return Err(Error::from(ErrorKind::UnexpectedEof).into());
    }
    Ok(line)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io::ErrorKind;
    use std::io::Read;

    use super::LINE_BYTES;
    use super::LINE_END;
    use super::read_line;
    use crate::bounded::ReadError;
    use crate::budget::tests;

    #[test]
    fn a_line_leaves_the_text_after_it() {
        let mut input = &b"first\n\nbody\n"[..];
        let mut budget = tests::ample();
        assert_eq!(read_line(&mut input, &mut budget).unwrap(), b"first");
        assert_eq!(read_line(&mut input, &mut budget).unwrap(), b"");
        assert_eq!(budget.reads.used(), 7);
        let mut rest = String::new();
        input.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "body\n");
    }

    #[test]
    fn a_line_has_an_end_inside_the_limit() {
        let mut longest = vec![b'a'; LINE_BYTES - 1];
        longest.push(LINE_END);
        assert!(read_line(&mut longest.as_slice(), &mut tests::ample()).is_ok());
        longest.insert(0, b'a');
        assert!(matches!(
            read_line(&mut longest.as_slice(), &mut tests::ample()),
            Err(ReadError::TooLarge)
        ));
        for input in ["", "first"] {
            assert!(matches!(
                read_line(&mut input.as_bytes(), &mut tests::ample()),
                Err(ReadError::Io(error)) if error.kind() == ErrorKind::UnexpectedEof
            ));
        }
    }
}
