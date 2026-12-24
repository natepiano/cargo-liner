//! The check of the size and the shape of JSON text before `serde_json` reads it.

use std::borrow::Cow;
use std::collections::BTreeSet;

use serde::de::DeserializeOwned;
use serde_json::Error;

/// The largest JSON text that `parse` gives to `serde_json`.
#[derive(Clone, Copy, Debug)]
pub(super) struct ShapeLimits {
    pub(super) bytes:  usize,
    /// The number of arrays and objects that are open at the same time.
    pub(super) depth:  usize,
    /// The number of values. An array or an object is one value, and a key is no value.
    pub(super) values: usize,
}

/// Why `parse` gave no value.
#[derive(Debug, thiserror::Error)]
pub(super) enum JsonError {
    #[error("the JSON text has too many bytes")]
    TooLarge,
    #[error("the JSON text has too many levels")]
    TooDeep,
    #[error("the JSON text has too many values")]
    TooManyValues,
    #[error("an object has the key `{0}` two times")]
    DuplicateKey(String),
    #[error(transparent)]
    Syntax(#[from] Error),
}

/// An array or an object with no end yet.
enum Container<'text> {
    Array,
    Object(BTreeSet<Cow<'text, [u8]>>),
}

/// What the next string is.
enum Position {
    Key,
    Value,
}

/// One pass over JSON text.
///
/// It does not find syntax errors. `serde_json` stops at the first one, and the counts are correct
/// up to that byte.
struct Scan<'text> {
    text:       &'text [u8],
    next:       usize,
    containers: Vec<Container<'text>>,
    position:   Position,
    values:     usize,
}

impl<'text> Scan<'text> {
    const fn new(text: &'text [u8]) -> Self {
        Self {
            text,
            next: 0,
            containers: Vec::new(),
            position: Position::Value,
            values: 0,
        }
    }

    fn check(mut self, limits: ShapeLimits) -> Result<(), JsonError> {
        while let Some(byte) = self.text.get(self.next) {
            let start = self.next;
            self.next += 1;
            match byte {
                b'{' => self.open(Container::Object(BTreeSet::new()), limits)?,
                b'[' => self.open(Container::Array, limits)?,
                b'}' | b']' => {
                    self.containers.pop();
                },
                b',' => self.position = self.first_position(),
                b':' => self.position = Position::Value,
                b' ' | b'\t' | b'\n' | b'\r' => {},
                b'"' => {
                    self.skip_string();
                    match (&self.position, self.containers.last_mut()) {
                        (Position::Key, Some(Container::Object(keys))) => {
                            let key = decoded(&self.text[start..self.next])?;
                            if let Some(repeated) = keys.replace(key) {
                                return Err(JsonError::DuplicateKey(
                                    String::from_utf8_lossy(&repeated).into_owned(),
                                ));
                            }
                        },
                        _ => self.count(limits)?,
                    }
                },
                _ => {
                    self.skip_scalar();
                    self.count(limits)?;
                },
            }
        }
        Ok(())
    }

    fn open(&mut self, container: Container<'text>, limits: ShapeLimits) -> Result<(), JsonError> {
        self.count(limits)?;
        if self.containers.len() >= limits.depth {
            return Err(JsonError::TooDeep);
        }
        self.containers.push(container);
        self.position = self.first_position();
        Ok(())
    }

    const fn count(&mut self, limits: ShapeLimits) -> Result<(), JsonError> {
        self.values += 1;
        if self.values > limits.values {
            return Err(JsonError::TooManyValues);
        }
        Ok(())
    }

    /// The position after the start of a container or after a comma.
    fn first_position(&self) -> Position {
        match self.containers.last() {
            Some(Container::Object(_)) => Position::Key,
            Some(Container::Array) | None => Position::Value,
        }
    }

    /// Moves `next` after the end of the string whose first quote is before it.
    fn skip_string(&mut self) {
        while let Some(byte) = self.text.get(self.next) {
            self.next += 1;
            match byte {
                b'"' => return,
                b'\\' => self.next = (self.next + 1).min(self.text.len()),
                _ => {},
            }
        }
    }

    /// Moves `next` to the end of a number, `true`, `false` or `null`.
    fn skip_scalar(&mut self) {
        self.next += self.text[self.next..]
            .iter()
            .take_while(|byte| {
                !matches!(
                    byte,
                    b'{' | b'[' | b'}' | b']' | b',' | b':' | b'"' | b' ' | b'\t' | b'\n' | b'\r'
                )
            })
            .count();
    }
}

/// Checks the shape of `text` and then reads it with `serde_json`.
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the mailbox files"))]
pub(super) fn parse<T: DeserializeOwned>(text: &[u8], limits: ShapeLimits) -> Result<T, JsonError> {
    if text.len() > limits.bytes {
        return Err(JsonError::TooLarge);
    }
    Scan::new(text).check(limits)?;
    Ok(serde_json::from_slice(text)?)
}

/// The bytes of a key in its quotes. A key with an escape gives the same bytes as its plain form.
fn decoded(quoted: &[u8]) -> Result<Cow<'_, [u8]>, JsonError> {
    if quoted.contains(&b'\\') {
        let key: String = serde_json::from_slice(quoted)?;
        return Ok(Cow::Owned(key.into_bytes()));
    }
    Ok(Cow::Borrowed(
        quoted
            .strip_prefix(b"\"")
            .and_then(|key| key.strip_suffix(b"\""))
            .unwrap_or(quoted),
    ))
}
