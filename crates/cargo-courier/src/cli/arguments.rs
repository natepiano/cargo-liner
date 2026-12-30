//! The reader for the words after a command.

use std::ffi::OsString;

use crate::constants::OPTION_PREFIX;
use crate::identity::MessageId;
use crate::outcome::Problem;

pub(crate) const PROGRAM_OPTION: &str = "--program";
pub(crate) const TO: &str = "--to";
pub(crate) const URGENT: &str = "--urgent";
pub(crate) const TEXT: &str = "--text";
pub(crate) const DURING_PAUSE: &str = "--during-pause";
pub(crate) const HUMAN: &str = "--human";
pub(crate) const KEY: &str = "--key";
pub(crate) const REPEAT_MINUTES: &str = "--repeat-minutes";
pub(crate) const STATUS_OPTIONS: [(&str, OptionForm); 3] = [
    (KEY, OptionForm::Value),
    (PROGRAM_OPTION, OptionForm::Value),
    (TO, OptionForm::Value),
];
pub(super) const SEND_OPTIONS: [(&str, OptionForm); 8] = [
    (KEY, OptionForm::Value),
    (REPEAT_MINUTES, OptionForm::Value),
    (PROGRAM_OPTION, OptionForm::Value),
    (HUMAN, OptionForm::Flag),
    (DURING_PAUSE, OptionForm::Flag),
    (TO, OptionForm::Value),
    (URGENT, OptionForm::Flag),
    (TEXT, OptionForm::Text),
];

/// What follows the name of an option.
#[derive(Clone, Copy)]
pub(crate) enum OptionForm {
    /// `--name value` or `--name=value`. The word after the name cannot be an option of the
    /// command, because the value is then missing.
    Value,
    /// The next word can also be an option name.
    Text,
    /// `--name` alone.
    Flag,
}

/// The presence of an option that has no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flag {
    Present,
    Absent,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ArgumentError {
    #[error("unknown option `{0}`")]
    UnknownOption(String),
    #[error("`{0}` is required")]
    Required(&'static str),
    #[error("`{0}` is empty")]
    Empty(&'static str),
    #[error("`{0}` needs a value")]
    MissingValue(&'static str),
    #[error("`{0}` takes no value")]
    UnexpectedValue(&'static str),
    #[error("`{0}` is present more than one time")]
    Repeated(&'static str),
    #[error("unexpected word `{0}`")]
    UnexpectedWord(String),
    #[error("`{}` is not UTF-8 text", .0.display())]
    NotText(OsString),
    #[error("{PROGRAM_OPTION} needs UTF-8 text")]
    ProgramNotText,
}

/// The unread words after a command.
pub(crate) struct Arguments {
    words: Vec<OsString>,
}

impl Arguments {
    pub(super) fn new(words: impl Iterator<Item = OsString>) -> Self {
        Self {
            words: words.collect(),
        }
    }

    pub(super) fn has_options(&self) -> bool {
        self.words.iter().any(|word| {
            word.as_encoded_bytes()
                .first()
                .is_some_and(|&byte| char::from(byte) == OPTION_PREFIX)
        })
    }

    /// Reads each word against `options`, the full list of option names with their dashes.
    pub(crate) fn read(
        &self,
        options: &[(&'static str, OptionForm)],
    ) -> Result<ReadArguments, ArgumentError> {
        let mut read = ReadArguments::default();
        let mut words = self.words.iter().map(|word| {
            word.to_str().ok_or_else(|| {
                if word
                    .as_encoded_bytes()
                    .strip_prefix(PROGRAM_OPTION.as_bytes())
                    .is_some_and(|suffix| suffix.starts_with(b"="))
                {
                    ArgumentError::ProgramNotText
                } else {
                    ArgumentError::NotText(word.clone())
                }
            })
        });
        while let Some(word) = words.next().transpose()? {
            if !word.starts_with(OPTION_PREFIX) {
                read.words.push(word.to_owned());
                continue;
            }
            let (name, inline) = word
                .split_once('=')
                .map_or((word, None), |(name, value)| (name, Some(value)));
            let (name, form) = options
                .iter()
                .copied()
                .find(|(option, _)| *option == name)
                .ok_or_else(|| ArgumentError::UnknownOption(name.to_owned()))?;
            match (form, inline) {
                (OptionForm::Value | OptionForm::Text, Some(value)) => {
                    read.values.push((name, value.to_owned()));
                },
                (OptionForm::Value | OptionForm::Text, None) => {
                    let is_option = |word: &str| {
                        let name = word.split_once('=').map_or(word, |(name, _)| name);
                        options.iter().any(|(option, _)| *option == name)
                    };
                    let value = words
                        .next()
                        .transpose()
                        .map_err(|error| {
                            if name == PROGRAM_OPTION {
                                ArgumentError::ProgramNotText
                            } else {
                                error
                            }
                        })?
                        .filter(|word| matches!(form, OptionForm::Text) || !is_option(word))
                        .ok_or(ArgumentError::MissingValue(name))?;
                    read.values.push((name, value.to_owned()));
                },
                (OptionForm::Flag, Some(_)) => return Err(ArgumentError::UnexpectedValue(name)),
                (OptionForm::Flag, None) => read.flags.push(name),
            }
        }
        Ok(read)
    }
}

/// The options and words of a command after the check against its option list.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ReadArguments {
    values: Vec<(&'static str, String)>,
    flags:  Vec<&'static str>,
    words:  Vec<String>,
}

impl ReadArguments {
    /// The value of an option that can be present one time only.
    pub(crate) fn value(&self, name: &'static str) -> Result<Option<&str>, ArgumentError> {
        let mut values = self.values(name);
        let first = values.next();
        values
            .next()
            .map_or(Ok(first), |_| Err(ArgumentError::Repeated(name)))
    }

    /// The text of an option that must be present.
    pub(crate) fn required(&self, name: &'static str) -> Result<&str, ArgumentError> {
        match self.value(name)? {
            None => Err(ArgumentError::Required(name)),
            Some(value) if value.trim().is_empty() => Err(ArgumentError::Empty(name)),
            Some(value) => Ok(value),
        }
    }

    /// Each value of an option, in the order of the words.
    fn values(&self, name: &'static str) -> impl Iterator<Item = &str> {
        self.values
            .iter()
            .filter(move |(option, _)| *option == name)
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn flag(&self, name: &'static str) -> Flag {
        if self.flags.contains(&name) {
            Flag::Present
        } else {
            Flag::Absent
        }
    }

    pub(crate) fn message_id(&self) -> Result<MessageId, Problem> {
        let [id] = self.words.as_slice() else {
            return Err(Problem::refuse("expected one message ID"));
        };
        MessageId::try_from(id.as_str()).map_err(Problem::refuse)
    }

    /// Refuses the first word of a command that takes options only.
    pub(crate) fn no_words(&self) -> Result<(), ArgumentError> {
        self.words.first().map_or(Ok(()), |word| {
            Err(ArgumentError::UnexpectedWord(word.clone()))
        })
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::ArgumentError;
    use super::Arguments;
    use super::Flag;
    use super::ReadArguments;
    use super::SEND_OPTIONS;

    fn read(words: &[&str]) -> Result<ReadArguments, ArgumentError> {
        Arguments::new(words.iter().map(Into::into)).read(&SEND_OPTIONS)
    }

    #[test]
    fn both_value_forms_keep_order_and_words() {
        let read = read(&["one", "--text", "--urgent", "--text=a=b", "two", "--urgent"]).unwrap();

        assert_eq!(
            read.values("--text").collect::<Vec<_>>(),
            ["--urgent", "a=b"]
        );
        assert_eq!(read.value("--text"), Err(ArgumentError::Repeated("--text")));
        assert_eq!(read.flag("--urgent"), Flag::Present);
        assert_eq!(read.words, ["one", "two"]);
    }

    #[test]
    fn a_value_can_look_like_an_option() {
        for (words, value) in [
            (&["--to=--urgent"][..], "--urgent"),
            (&["--to", "--other"], "--other"),
            (&["--to", "-"], "-"),
        ] {
            let read = read(words).unwrap();
            assert_eq!(read.value("--to"), Ok(Some(value)));
            assert_eq!(read.flag("--urgent"), Flag::Absent);
        }
    }

    #[test]
    fn an_option_that_does_not_fit_the_list_is_an_error() {
        for (words, error) in [
            (
                &["--t", "body"][..],
                ArgumentError::UnknownOption("--t".to_owned()),
            ),
            (&["-u"], ArgumentError::UnknownOption("-u".to_owned())),
            (&["--to"], ArgumentError::MissingValue("--to")),
            (&["--text"], ArgumentError::MissingValue("--text")),
            (
                &["--to", "--urgent", "--to", "stop"],
                ArgumentError::MissingValue("--to"),
            ),
            (&["--to", "--to"], ArgumentError::MissingValue("--to")),
            (
                &["--to", "--program=tools/check.py"],
                ArgumentError::MissingValue("--to"),
            ),
            (
                &["--urgent=yes"],
                ArgumentError::UnexpectedValue("--urgent"),
            ),
        ] {
            assert_eq!(read(words), Err(error), "{words:?}");
        }
    }
}
