//! The reader of one `.conf` file.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;
use std::string::FromUtf8Error;

use super::constants::FILE_BYTES;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;

/// Why no setting of a file is known.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ConfFileError {
    #[error(transparent)]
    Unreadable(ReadError),
    #[error("the file has more than {FILE_BYTES} bytes")]
    TooLarge,
    #[error("the file is not UTF-8 text")]
    NotText(#[from] FromUtf8Error),
}

impl From<ReadError> for ConfFileError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::TooLarge => Self::TooLarge,
            error => Self::Unreadable(error),
        }
    }
}

/// The settings of one file by full name. The first line of a name wins.
#[derive(Debug)]
pub(super) struct ConfFile {
    values: BTreeMap<String, String>,
}

impl ConfFile {
    pub(super) fn read(path: &Path, budget: &mut Budget) -> Result<Self, ConfFileError> {
        let file = File::open(path).map_err(ReadError::from)?;
        let bytes = bounded::read_capped(file, FILE_BYTES, budget)?;
        Ok(Self::from(String::from_utf8(bytes)?.as_str()))
    }

    /// The value of `key` on `host`: the line `<key>.<host>` replaces the line `<key>`.
    pub(super) fn value(&self, key: &str, host: &str) -> Option<&str> {
        self.values
            .get(&format!("{key}.{host}"))
            .or_else(|| self.values.get(key))
            .map(String::as_str)
    }
}

impl From<&str> for ConfFile {
    fn from(text: &str) -> Self {
        let mut values = BTreeMap::new();
        let mut section = "";
        for line in text.lines() {
            let line = without_comment(line).trim();
            if let Some(rest) = line.strip_prefix('[') {
                section = rest.split(']').next().unwrap_or(rest).trim();
            } else if let Some((key, value)) = line.split_once('=') {
                let key = key.trim();
                let name = if section.is_empty() {
                    key.to_owned()
                } else {
                    format!("{section}.{key}")
                };
                values
                    .entry(name)
                    .or_insert_with(|| value.trim().to_owned());
            }
        }
        Self { values }
    }
}

/// A `#` starts a comment at the start of a line or after white space.
fn without_comment(line: &str) -> &str {
    let comment = line.match_indices('#').find(|(index, _)| {
        line[..*index]
            .chars()
            .next_back()
            .is_none_or(|before| before.is_ascii_whitespace())
    });
    comment.map_or(line, |(index, _)| &line[..index])
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::ConfFile;
    use super::ConfFileError;
    use super::FILE_BYTES;
    use crate::budget::tests;

    #[test]
    fn the_first_line_of_a_name_wins() {
        let file = ConfFile::from(
            "# note\n a = 1 # note\na=2\nb=x#y\nno value\n[ part ] # note\na=3\n\
             c.d=4\nempty=\n[]\nlast=a=b",
        );
        for (key, value) in [
            ("a", Some("1")),
            ("b", Some("x#y")),
            ("no value", None),
            ("part.a", Some("3")),
            ("part.c.d", Some("4")),
            ("part.empty", Some("")),
            ("last", Some("a=b")),
        ] {
            assert_eq!(file.value(key, "host"), value, "{key}");
        }
    }

    #[test]
    fn the_line_of_a_host_replaces_the_common_line() {
        let file = ConfFile::from("a=1\na.builder=2\nb.builder=3");
        assert_eq!(file.value("a", "builder"), Some("2"));
        assert_eq!(file.value("a", "laptop"), Some("1"));
        assert_eq!(file.value("b", "builder"), Some("3"));
        assert_eq!(file.value("b", "laptop"), None);
    }

    #[test]
    fn a_file_has_a_size_limit_and_is_text() {
        let folder = TempDir::new().unwrap();
        // Each case has its own file, because a second write to one file can wait for the disk.
        let read = |name: &str, bytes: &[u8]| {
            let path = folder.path().join(name);
            fs::write(&path, bytes).unwrap();
            ConfFile::read(&path, &mut tests::ample())
        };
        let mut bytes = b"a=1\n#".to_vec();
        bytes.resize(FILE_BYTES, b'x');
        assert_eq!(
            read("largest", &bytes).unwrap().value("a", "host"),
            Some("1")
        );
        bytes.push(b'x');
        assert!(matches!(
            read("too-large", &bytes),
            Err(ConfFileError::TooLarge)
        ));
        assert!(matches!(
            read("not-text", &[0xff]),
            Err(ConfFileError::NotText(_))
        ));
    }
}
