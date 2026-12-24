//! The options that name the recipient and the sender of a message.

use super::arguments::ArgumentError;
use super::arguments::Flag;
use super::arguments::ReadArguments;
use crate::address::Address;
use crate::address::AddressError;
use crate::constants::FROM;
use crate::constants::HERE;
use crate::constants::MACHINE;
use crate::constants::TO;
use crate::identity::IdentityError;
use crate::identity::MachineName;
use crate::routing::Scope;
use crate::routing::SenderName;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RecipientError {
    #[error(transparent)]
    Address(#[from] AddressError),
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error("`{name}`: {0}", name = MACHINE)]
    Machine(IdentityError),
}

/// The two ends of a message, as the options of `send` and `status` name them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RecipientOptions {
    /// The recipient address as the command got it.
    pub(crate) to:      String,
    pub(crate) address: Address,
    pub(crate) from:    SenderName,
    pub(crate) scope:   Scope,
}

impl TryFrom<&ReadArguments> for RecipientOptions {
    type Error = RecipientError;

    fn try_from(read_arguments: &ReadArguments) -> Result<Self, Self::Error> {
        let to = read_arguments.required(TO)?;
        Ok(Self {
            to:      to.to_owned(),
            address: Address::try_from(to)?,
            from:    read_arguments
                .filled(FROM)?
                .map_or(SenderName::FromRecord, |name| {
                    SenderName::Given(name.to_owned())
                }),
            scope:   scope(read_arguments)?,
        })
    }
}

fn scope(read_arguments: &ReadArguments) -> Result<Scope, RecipientError> {
    match (read_arguments.value(MACHINE)?, read_arguments.flag(HERE)) {
        (Some(_), Flag::Present) => Err(ArgumentError::Exclusive(MACHINE, HERE).into()),
        (Some(name), Flag::Absent) => MachineName::try_from(name)
            .map(Scope::Machine)
            .map_err(RecipientError::Machine),
        (None, Flag::Present) => Ok(Scope::Here),
        (None, Flag::Absent) => Ok(Scope::Any),
    }
}
