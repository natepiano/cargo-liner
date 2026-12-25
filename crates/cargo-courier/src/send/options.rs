//! The options of `send` and what the command does with each one.

use std::path::PathBuf;
use std::time::Duration;

use super::body::BodySource;
use super::constants::FILE;
use super::constants::HANDLED_OPTIONS;
use super::constants::HUMAN;
use super::constants::REFUSED_OPTIONS;
use super::constants::STANDARD_INPUT;
use super::constants::SUMMARY;
use super::constants::TEXT;
use super::constants::TIMEOUT;
use super::constants::URGENT;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::cli::arguments::Flag;
use crate::cli::arguments::ReadArguments;
use crate::cli::recipient_options::RecipientError;
use crate::cli::recipient_options::RecipientOptions;
use crate::constants::ID;
use crate::constants::PROGRAM;
use crate::identity::IdentityError;
use crate::identity::MessageId;
use crate::message::Protection;
use crate::message::UrgentFlag;

/// How long the command tries to deliver routine mail.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Timeout {
    FromSettings,
    Given(Duration),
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

/// Where the ID of the message comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IdSource {
    /// This command makes the ID, so no earlier command sent the message.
    New,
    /// The caller gave the ID, so an earlier command can have sent the message.
    Given(MessageId),
}

impl TryFrom<&ReadArguments> for IdSource {
    type Error = OptionError;

    fn try_from(read_arguments: &ReadArguments) -> Result<Self, Self::Error> {
        read_arguments.value(ID)?.map_or(Ok(Self::New), |text| {
            MessageId::try_from(text)
                .map(Self::Given)
                .map_err(OptionError::Id)
        })
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error("`{ID}`: {0}")]
    Id(IdentityError),
    #[error("{program} does not handle {0}; use send.py", program = PROGRAM)]
    NotHandled(&'static str),
    #[error(transparent)]
    Recipient(#[from] RecipientError),
    #[error("`{0}` is not a number of seconds above 0")]
    Timeout(String),
}

/// The options of one `send` command after each check that needs no file.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SendOptions {
    pub(super) id_source:  IdSource,
    pub(super) recipient:  RecipientOptions,
    pub(super) body:       BodySource,
    pub(super) urgent:     UrgentFlag,
    pub(super) protection: Protection,
    pub(super) timeout:    Timeout,
}

impl SendOptions {
    pub(super) fn read(arguments: &Arguments) -> Result<Self, OptionError> {
        let read_arguments = arguments.read(&[HANDLED_OPTIONS, REFUSED_OPTIONS].concat())?;
        if let Some(option) = refused_option(&read_arguments) {
            return Err(OptionError::NotHandled(option));
        }
        read_arguments.no_words()?;
        // An old command line can give a summary. It must have a value, and nothing uses it.
        read_arguments.filled(SUMMARY)?;
        Ok(Self {
            id_source:  IdSource::try_from(&read_arguments)?,
            recipient:  RecipientOptions::try_from(&read_arguments)?,
            body:       BodySource::try_from(&read_arguments)?,
            urgent:     match read_arguments.flag(URGENT) {
                Flag::Present => UrgentFlag::Present,
                Flag::Absent => UrgentFlag::Absent,
            },
            protection: match read_arguments.flag(HUMAN) {
                Flag::Present => Protection::Protected,
                Flag::Absent => Protection::Normal,
            },
            timeout:    Timeout::try_from(&read_arguments)?,
        })
    }
}

impl TryFrom<&ReadArguments> for BodySource {
    type Error = OptionError;

    fn try_from(read_arguments: &ReadArguments) -> Result<Self, Self::Error> {
        match (read_arguments.value(TEXT)?, read_arguments.value(FILE)?) {
            (Some(_), Some(_)) => Err(ArgumentError::Exclusive(TEXT, FILE).into()),
            (Some(text), None) => Ok(Self::Text(text.to_owned())),
            (None, None | Some(STANDARD_INPUT)) => Ok(Self::StandardInput),
            (None, Some(path)) => Ok(Self::File(PathBuf::from(path))),
        }
    }
}

fn refused_option(read_arguments: &ReadArguments) -> Option<&'static str> {
    REFUSED_OPTIONS.iter().map(|(name, _)| *name).find(|name| {
        read_arguments.flag(name) == Flag::Present || read_arguments.values(name).next().is_some()
    })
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
    use super::IdSource;
    use super::OptionError;
    use super::SendOptions;
    use super::Timeout;
    use crate::address::Address;
    use crate::cli::arguments::Arguments;
    use crate::cli::recipient_options::RecipientOptions;
    use crate::identity::MachineName;
    use crate::identity::MessageId;
    use crate::identity::NativeId;
    use crate::message::Protection;
    use crate::message::UrgentFlag;
    use crate::routing::Scope;
    use crate::routing::SenderName;
    use crate::shared_fixture::VERSION_4;
    use crate::shared_fixture::VERSION_7;

    fn read(words: &[&str]) -> Result<SendOptions, OptionError> {
        SendOptions::read(&Arguments::new("send", words.iter().map(Into::into)))
    }

    #[test]
    fn the_recipient_alone_gives_the_default_of_each_option() {
        assert_eq!(
            read(&["--to", "builder"]),
            Ok(SendOptions {
                id_source:  IdSource::New,
                recipient:  RecipientOptions {
                    to:      "builder".to_owned(),
                    address: Address::Name("builder".to_owned()),
                    from:    SenderName::FromRecord,
                    scope:   Scope::Any,
                },
                body:       BodySource::StandardInput,
                urgent:     UrgentFlag::Absent,
                protection: Protection::Normal,
                timeout:    Timeout::FromSettings,
            })
        );
    }

    #[test]
    fn each_option_sets_its_own_part() {
        let to = format!("codex:{VERSION_4}");
        let words = format!(
            "--to {to} --from tester --file notes.txt --urgent --summary short --human \
             --machine laptop --timeout 1.5 --id {VERSION_7}"
        );
        assert_eq!(
            read(&words.split_whitespace().collect::<Vec<_>>()),
            Ok(SendOptions {
                id_source:  IdSource::Given(MessageId::try_from(VERSION_7).unwrap()),
                recipient:  RecipientOptions {
                    to,
                    address: Address::Conversation(NativeId::Codex(VERSION_4.to_owned())),
                    from: SenderName::Given("tester".to_owned()),
                    scope: Scope::Machine(MachineName::try_from("laptop").unwrap()),
                },
                body:       BodySource::File(PathBuf::from("notes.txt")),
                urgent:     UrgentFlag::Present,
                protection: Protection::Protected,
                timeout:    Timeout::Given(Duration::from_millis(1500)),
            })
        );

        let options = read(&["--to=builder", "--text=a=b", "--here"]).unwrap();
        assert_eq!(options.body, BodySource::Text("a=b".to_owned()));
        assert_eq!(options.recipient.scope, Scope::Here);
        let options = read(&["--to", "builder", "--file", "-"]).unwrap();
        assert_eq!(options.body, BodySource::StandardInput);
        assert!(read(&["--to", "builder", "--summary", ""]).is_err());
    }
}
