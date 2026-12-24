//! The options of `send` and what the command does with each one.

use std::path::PathBuf;
use std::time::Duration;

use super::body::BodySource;
use super::constants::FILE;
use super::constants::FROM;
use super::constants::HANDLED_OPTIONS;
use super::constants::HERE;
use super::constants::HUMAN;
use super::constants::MACHINE;
use super::constants::REFUSED_OPTIONS;
use super::constants::STANDARD_INPUT;
use super::constants::SUMMARY;
use super::constants::TEXT;
use super::constants::TIMEOUT;
use super::constants::TO;
use super::constants::URGENT;
use super::constants::USER;
use super::constants::USER_PUSH;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::cli::arguments::Flag;
use crate::cli::arguments::ReadArguments;
use crate::constants::PROGRAM;
use crate::identity::IdentityError;
use crate::identity::MachineName;
use crate::message::Protection;
use crate::message::UrgentFlag;

/// The options of one `send` command after each check that needs no file.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SendOptions {
    /// The recipient address as the sender wrote it.
    to:              String,
    from:            SenderName,
    pub(super) body: BodySource,
    urgent:          UrgentFlag,
    /// A short label of the message. Without it, the message has no label.
    summary:         Option<String>,
    protection:      Protection,
    location:        Location,
    timeout:         Timeout,
}

/// The sender name that the recipient sees.
#[derive(Debug, PartialEq, Eq)]
enum SenderName {
    /// The record of the sender gives the name.
    FromRecord,
    Given(String),
}

/// Where `send` looks for the recipient.
#[derive(Debug, PartialEq, Eq)]
enum Location {
    Any,
    Here,
    Machine(MachineName),
}

/// How long the command tries to deliver routine mail.
#[derive(Debug, PartialEq, Eq)]
enum Timeout {
    FromSettings,
    Given(Duration),
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error("`{0}` is empty")]
    Empty(&'static str),
    #[error("`{0}` and `{1}` exclude each other")]
    Exclusive(&'static str, &'static str),
    #[error("`{name}`: {0}", name = MACHINE)]
    Machine(IdentityError),
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error("{program} does not handle {0}; use send.py", program = PROGRAM)]
    NotHandled(&'static str),
    #[error("`{0}` is not a number of seconds above 0")]
    Timeout(String),
    #[error("unexpected word `{0}`")]
    UnexpectedWord(String),
}

impl SendOptions {
    pub(super) fn read(arguments: &Arguments) -> Result<Self, OptionError> {
        let read_arguments = arguments.read(&[HANDLED_OPTIONS, REFUSED_OPTIONS].concat())?;
        if let Some(option) = refused_option(&read_arguments) {
            return Err(OptionError::NotHandled(option));
        }
        if let Some(word) = read_arguments.words().first() {
            return Err(OptionError::UnexpectedWord(word.clone()));
        }
        Ok(Self {
            to:         filled(&read_arguments, TO)?.ok_or(OptionError::Missing(TO))?,
            from:       filled(&read_arguments, FROM)?
                .map_or(SenderName::FromRecord, SenderName::Given),
            body:       BodySource::try_from(&read_arguments)?,
            urgent:     match read_arguments.flag(URGENT) {
                Flag::Present => UrgentFlag::Present,
                Flag::Absent => UrgentFlag::Absent,
            },
            summary:    filled(&read_arguments, SUMMARY)?,
            protection: match read_arguments.flag(HUMAN) {
                Flag::Present => Protection::Protected,
                Flag::Absent => Protection::Normal,
            },
            location:   Location::try_from(&read_arguments)?,
            timeout:    Timeout::try_from(&read_arguments)?,
        })
    }
}

fn refused_option(read_arguments: &ReadArguments) -> Option<&'static str> {
    if read_arguments.values(TO).any(|address| address == USER) {
        return Some(USER_PUSH);
    }
    REFUSED_OPTIONS.iter().map(|(name, _)| *name).find(|name| {
        read_arguments.flag(name) == Flag::Present || read_arguments.values(name).next().is_some()
    })
}

/// The value of an option that needs some text.
fn filled(
    read_arguments: &ReadArguments,
    name: &'static str,
) -> Result<Option<String>, OptionError> {
    match read_arguments.value(name)? {
        Some(value) if value.trim().is_empty() => Err(OptionError::Empty(name)),
        value => Ok(value.map(str::to_owned)),
    }
}

impl TryFrom<&ReadArguments> for BodySource {
    type Error = OptionError;

    fn try_from(read_arguments: &ReadArguments) -> Result<Self, Self::Error> {
        match (read_arguments.value(TEXT)?, read_arguments.value(FILE)?) {
            (Some(_), Some(_)) => Err(OptionError::Exclusive(TEXT, FILE)),
            (Some(text), None) => Ok(Self::Text(text.to_owned())),
            (None, None | Some(STANDARD_INPUT)) => Ok(Self::StandardInput),
            (None, Some(path)) => Ok(Self::File(PathBuf::from(path))),
        }
    }
}

impl TryFrom<&ReadArguments> for Location {
    type Error = OptionError;

    fn try_from(read_arguments: &ReadArguments) -> Result<Self, Self::Error> {
        match (read_arguments.value(MACHINE)?, read_arguments.flag(HERE)) {
            (Some(_), Flag::Present) => Err(OptionError::Exclusive(MACHINE, HERE)),
            (Some(name), Flag::Absent) => MachineName::try_from(name)
                .map(Self::Machine)
                .map_err(OptionError::Machine),
            (None, Flag::Present) => Ok(Self::Here),
            (None, Flag::Absent) => Ok(Self::Any),
        }
    }
}

impl TryFrom<&ReadArguments> for Timeout {
    type Error = OptionError;

    fn try_from(read_arguments: &ReadArguments) -> Result<Self, Self::Error> {
        let Some(text) = read_arguments.value(TIMEOUT)? else {
            return Ok(Self::FromSettings);
        };
        text.parse()
            .ok()
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
            .filter(|duration| !duration.is_zero())
            .map(Self::Given)
            .ok_or_else(|| OptionError::Timeout(text.to_owned()))
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::BodySource;
    use super::Location;
    use super::OptionError;
    use super::SendOptions;
    use super::SenderName;
    use super::Timeout;
    use crate::cli::arguments::Arguments;
    use crate::identity::MachineName;
    use crate::message::Protection;
    use crate::message::UrgentFlag;

    fn read(words: &[&str]) -> Result<SendOptions, OptionError> {
        SendOptions::read(&Arguments::new("send", words.iter().map(Into::into)))
    }

    #[test]
    fn the_recipient_alone_gives_the_default_of_each_option() {
        assert_eq!(
            read(&["--to", "builder"]),
            Ok(SendOptions {
                to:         "builder".to_owned(),
                from:       SenderName::FromRecord,
                body:       BodySource::StandardInput,
                urgent:     UrgentFlag::Absent,
                summary:    None,
                protection: Protection::Normal,
                location:   Location::Any,
                timeout:    Timeout::FromSettings,
            })
        );
    }

    #[test]
    fn each_option_sets_its_own_part() {
        let words = "--to codex:a-1 --from tester --file notes.txt --urgent --summary short \
                     --human --machine laptop --timeout 1.5";
        assert_eq!(
            read(&words.split_whitespace().collect::<Vec<_>>()),
            Ok(SendOptions {
                to:         "codex:a-1".to_owned(),
                from:       SenderName::Given("tester".to_owned()),
                body:       BodySource::File(PathBuf::from("notes.txt")),
                urgent:     UrgentFlag::Present,
                summary:    Some("short".to_owned()),
                protection: Protection::Protected,
                location:   Location::Machine(MachineName::try_from("laptop").unwrap()),
                timeout:    Timeout::Given(Duration::from_millis(1500)),
            })
        );

        let options = read(&["--to=builder", "--text=a=b", "--here"]).unwrap();
        assert_eq!(options.body, BodySource::Text("a=b".to_owned()));
        assert_eq!(options.location, Location::Here);
        let options = read(&["--to", "builder", "--file", "-"]).unwrap();
        assert_eq!(options.body, BodySource::StandardInput);
    }
}
