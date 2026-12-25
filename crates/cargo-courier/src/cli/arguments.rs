//! The reader for the words after a command.

use std::ffi::OsString;
use std::fmt::Display;
use std::process::ExitCode;

use crate::cli;
use crate::constants::FAILURE_STATUS;
use crate::constants::OPTION_PREFIX;
use crate::constants::PROGRAM;
use crate::constants::USAGE_STATUS;
use crate::outcome::Outcome;
use crate::outcome::Report;

/// What follows the name of an option.
#[derive(Clone, Copy)]
pub(crate) enum OptionForm {
    /// `--name value` or `--name=value`. The word after the name cannot be an option of the
    /// command, because the value is then missing.
    Value,
    /// The same for a text that can be any word.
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
    #[error("`{0}` and `{1}` exclude each other")]
    Exclusive(&'static str, &'static str),
    #[error("`{0}` needs a value")]
    MissingValue(&'static str),
    #[error("`{0}` takes no value")]
    UnexpectedValue(&'static str),
    #[error("`{0}` is present more than one time")]
    Repeated(&'static str),
    #[error("the {0} is missing")]
    MissingWord(&'static str),
    #[error("unexpected word `{0}`")]
    UnexpectedWord(String),
    #[error("`{}` is not UTF-8 text", .0.display())]
    NotText(OsString),
}

/// The unread words after a command.
pub(crate) struct Arguments {
    command: &'static str,
    words:   Vec<OsString>,
}

impl Arguments {
    pub(crate) fn new(command: &'static str, words: impl Iterator<Item = OsString>) -> Self {
        Self {
            command,
            words: words.collect(),
        }
    }

    /// Takes the next word, which selects a part of the command.
    pub(crate) fn take_word(&mut self) -> Option<OsString> {
        (!self.words.is_empty()).then(|| self.words.remove(0))
    }

    /// Gives the command the longer name that its messages show.
    pub(crate) fn renamed(self, command: &'static str) -> Self { Self { command, ..self } }

    /// Reads each word against `options`, the full list of option names with their dashes.
    pub(crate) fn read(
        &self,
        options: &[(&'static str, OptionForm)],
    ) -> Result<ReadArguments, ArgumentError> {
        let mut read = ReadArguments::default();
        let mut words = self.words.iter().map(|word| {
            word.to_str()
                .ok_or_else(|| ArgumentError::NotText(word.clone()))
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
                    let is_option = |word: &str| options.iter().any(|(option, _)| *option == word);
                    let value = words
                        .next()
                        .transpose()?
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

    /// Prints a usage error of this command to stderr.
    pub(crate) fn usage_error(self, message: impl Display) -> ExitCode {
        cli::print_error(format_args!("{PROGRAM} {}: {message}", self.command));
        ExitCode::from(USAGE_STATUS)
    }

    /// Prints the failure of this command to stderr.
    pub(crate) fn failure(self, message: impl Display) -> ExitCode {
        cli::print_error(format_args!("{PROGRAM} {}: {message}", self.command));
        ExitCode::from(FAILURE_STATUS)
    }

    /// Refuses a command that has no function yet. Such a command has no options.
    pub(crate) fn not_built(self) -> ExitCode {
        if let Err(error) = self.read(&[]) {
            return self.usage_error(error);
        }
        let detail = format!("{PROGRAM} {} is not built", self.command);
        cli::print(&Report::new(Outcome::Refused, detail))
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

    /// The value of an option that needs some text.
    pub(crate) fn filled(&self, name: &'static str) -> Result<Option<&str>, ArgumentError> {
        match self.value(name)? {
            Some(value) if value.trim().is_empty() => Err(ArgumentError::Empty(name)),
            value => Ok(value),
        }
    }

    /// The text of an option that must be present.
    pub(crate) fn required(&self, name: &'static str) -> Result<&str, ArgumentError> {
        self.filled(name)?.ok_or(ArgumentError::Required(name))
    }

    /// Each value of an option, in the order of the words.
    pub(crate) fn values(&self, name: &'static str) -> impl Iterator<Item = &str> {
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

    pub(crate) fn words(&self) -> &[String] { &self.words }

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
    use super::OptionForm;
    use super::ReadArguments;

    const OPTIONS: [(&str, OptionForm); 3] = [
        ("--summary", OptionForm::Value),
        ("--text", OptionForm::Text),
        ("--urgent", OptionForm::Flag),
    ];

    fn read(words: &[&str]) -> Result<ReadArguments, ArgumentError> {
        Arguments::new("send", words.iter().map(Into::into)).read(&OPTIONS)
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
        assert_eq!(read.words(), ["one", "two"]);
    }

    #[test]
    fn a_value_can_look_like_an_option() {
        for (words, value) in [
            (&["--summary=--urgent"][..], "--urgent"),
            (&["--summary", "--other"], "--other"),
            (&["--summary", "-"], "-"),
        ] {
            let read = read(words).unwrap();
            assert_eq!(read.value("--summary"), Ok(Some(value)));
            assert_eq!(read.flag("--urgent"), Flag::Absent);
        }
    }

    #[test]
    fn an_option_that_does_not_fit_the_list_is_an_error() {
        for (words, error) in [
            (
                &["--tex", "body"][..],
                ArgumentError::UnknownOption("--tex".to_owned()),
            ),
            (&["-u"], ArgumentError::UnknownOption("-u".to_owned())),
            (&["--text"], ArgumentError::MissingValue("--text")),
            (
                &["--summary", "--urgent", "--text", "stop"],
                ArgumentError::MissingValue("--summary"),
            ),
            (
                &["--summary", "--summary"],
                ArgumentError::MissingValue("--summary"),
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
