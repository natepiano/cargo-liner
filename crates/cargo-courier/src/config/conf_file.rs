//! The reader of one `.conf` file.

use std::collections::BTreeMap;
use std::path::Path;
use std::string::FromUtf8Error;

use super::constants::BLANKS;
use super::constants::FILE_BYTES;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::constants::LINE_BREAKS;
use crate::support::regular_file;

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

/// The settings of one file by name. The first line of a name wins.
#[derive(Debug)]
pub(super) struct ConfFile {
    values: BTreeMap<String, (usize, String)>,
}

impl ConfFile {
    pub(super) fn read(path: &Path, budget: &mut Budget) -> Result<Self, ConfFileError> {
        let file = regular_file::open(path).map_err(ReadError::from)?;
        let bytes = bounded::read_capped(file, FILE_BYTES, budget)?;
        Ok(Self::from(String::from_utf8(bytes)?.as_str()))
    }

    /// The line of `key` on `host`: the line `<key>.<host>` replaces the line `<key>`.
    pub(super) fn line(&self, key: &str, host: &str) -> Option<SettingLine<'_>> {
        self.values
            .get_key_value(&format!("{key}.{host}"))
            .or_else(|| self.values.get_key_value(key))
            .map(|(name, (number, value))| SettingLine {
                number: *number,
                name,
                value,
            })
    }
}

impl From<&str> for ConfFile {
    fn from(text: &str) -> Self {
        let mut values = BTreeMap::new();
        for (index, line) in text.replace("\r\n", "\n").split(LINE_BREAKS).enumerate() {
            let line = without_comment(line).trim_matches(BLANKS);
            // A section line helps a person to read the file. No name contains its section.
            if line.starts_with('[') {
                continue;
            }
            if let Some((name, value)) = line.split_once('=') {
                values
                    .entry(name.trim_matches(BLANKS).to_owned())
                    .or_insert_with(|| (index + 1, value.trim_matches(BLANKS).to_owned()));
            }
        }
        Self { values }
    }
}

/// The line that sets a setting. The name includes the host where the line has one.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SettingLine<'a> {
    pub(super) number: usize,
    pub(super) name:   &'a str,
    pub(super) value:  &'a str,
}

/// A `#` starts a comment at the start of a line or after a blank.
fn without_comment(line: &str) -> &str {
    let comment = line.match_indices('#').find(|(index, _)| {
        line[..*index]
            .chars()
            .next_back()
            .is_none_or(|before| BLANKS.contains(&before))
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
    use super::SettingLine;
    use crate::budget::tests;

    fn value<'a>(file: &'a ConfFile, key: &str, host: &str) -> Option<&'a str> {
        file.line(key, host).map(|line| line.value)
    }

    #[test]
    fn the_first_line_of_a_name_wins() {
        let file = ConfFile::from(
            "# note\n a = 1 # note\na=2\nb=x#y\nno value\n[ part ] # note\na=3\n\
             c.d=4\nempty=\n[]\nlast=a=b\u{b}after=5\r\n\tblank\t=\t6\t# note\nwide=\u{a0}7",
        );
        for (key, expected) in [
            ("a", Some("1")),
            ("b", Some("x#y")),
            ("no value", None),
            ("part.a", None),
            ("c.d", Some("4")),
            ("empty", Some("")),
            ("last", Some("a=b")),
            ("after", Some("5")),
            ("blank", Some("6")),
            ("wide", Some("\u{a0}7")),
        ] {
            assert_eq!(value(&file, key, "host"), expected, "{key}");
        }
    }

    #[test]
    fn the_line_of_a_host_replaces_the_common_line() {
        let file = ConfFile::from("a=1\na.builder=2\nb.builder=3");
        for (key, host, name, value, number) in [
            ("a", "builder", "a.builder", "2", 2),
            ("a", "laptop", "a", "1", 1),
            ("b", "builder", "b.builder", "3", 3),
        ] {
            assert_eq!(
                file.line(key, host),
                Some(SettingLine {
                    number,
                    name,
                    value
                })
            );
        }
        assert_eq!(file.line("b", "laptop"), None);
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
            value(&read("largest", &bytes).unwrap(), "a", "host"),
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
