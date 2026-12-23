//! Match the JSON text that Python stores in ledger rows.

use std::fmt::Write;
use std::io;

use serde::Serialize;
use serde_json::Error;
use serde_json::ser::Formatter;

/// Encode JSON with Python's default separators and ASCII escapes.
pub(crate) fn spaced_python_json(value: &impl Serialize) -> Result<String, Error> {
    let mut json = Vec::new();
    value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut json,
        PythonSeparators,
    ))?;
    let serialized = String::from_utf8(json)
        .map_err(io::Error::other)
        .map_err(Error::io)?;
    python_ascii_json(&serialized)
}

struct PythonSeparators;

impl Formatter for PythonSeparators {
    fn begin_array_value<W: io::Write + ?Sized>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_key<W: io::Write + ?Sized>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.begin_array_value(writer, first)
    }

    fn begin_object_value<W: io::Write + ?Sized>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b": ")
    }
}

/// Apply Python's ASCII escapes to serialized JSON.
pub(crate) fn python_ascii_json(serialized: &str) -> Result<String, Error> {
    let mut ascii = String::with_capacity(serialized.len());
    for character in serialized.chars() {
        if character <= '~' {
            ascii.push(character);
        } else {
            // Python ensure_ascii escapes all non-ASCII code units, including DEL.
            for unit in character.encode_utf16(&mut [0; 2]) {
                write!(ascii, "\\u{unit:04x}")
                    .map_err(std::io::Error::other)
                    .map_err(Error::io)?;
            }
        }
    }
    Ok(ascii)
}

pub(crate) fn hexadecimal(bytes: &[u8]) -> String {
    const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0f])
        .map(|nibble| char::from(HEX_DIGITS[usize::from(nibble)]))
        .collect()
}
