//! The failure of the search for a route.

use std::io::Error;

use crate::bounded::ReadError;
use crate::bounded::file_tail::TailError;
use crate::budget::AllowanceError;
use crate::budget::DeadlineError;
use crate::constants::HomeError;
use crate::identity::Family;
use crate::routing::RoutingError;

/// Why no route is proved. Nothing went to the recipient.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RouteError {
    #[error("the {0} route is off")]
    Off(Family),
    #[error("the conversation is not of the family of this route")]
    WrongFamily,
    #[error("`machines.conf` has no alias for this machine")]
    ThisMachine,
    #[error("no Courier holds this route")]
    NoCourier,
    #[error("the endpoint of the Courier is stale")]
    StaleEndpoint,
    #[error("the recipient is not live")]
    NotLive,
    /// The search for the process of the recipient stopped at this limit, so this says nothing
    /// about the recipient.
    #[error("the session records have more than {0} bytes")]
    SessionRecordsTooLarge(u64),
    #[error("the record of the conversation is not found")]
    NoTranscript,
    #[error("more than one record of the conversation exists")]
    SeveralTranscripts,
    /// The staff record names no account for the conversation.
    #[error("the account of the conversation is not known")]
    UnknownAccount,
    #[error("no server is proved to own the conversation")]
    NoServer,
    #[cfg(target_os = "linux")]
    #[error("all places for Codex servers are in use")]
    ServersFull,
    #[cfg(target_os = "linux")]
    #[error(
        "the Codex server of this account ended 3 times; the next start is possible at {until}"
    )]
    ThirdEnd {
        until:   String,
        account: String,
        cause:   String,
        peak:    String,
    },
    #[cfg(target_os = "linux")]
    #[error("the Codex server of this account ended 3 times; the next start is possible at {0}")]
    ServerPaused(String),
    #[error("more than one server can own the conversation")]
    SeveralOwners,
    #[error("the server refused the connection")]
    ServerRefused,
    /// The search for the owner used all of its bytes, and not the bytes of the attempt.
    #[error("the proof of the owner of the conversation reads more than {0} bytes")]
    ProofTooLarge(u64),
    /// The attempt read almost all of its bytes, or had too few left for the next read.
    #[error("the attempt read {read} of the {allowance} bytes that it permits before the write")]
    ReadLimit { allowance: u64, read: u64 },
    /// A size test found that the bytes that are left are too few. `required` is for the smallest
    /// delivery that is possible.
    #[error("the delivery needs {required} more bytes, and the attempt has {allowance} bytes left")]
    ReadsTooLarge { allowance: u64, required: u64 },
    #[error(transparent)]
    Allowance(#[from] AllowanceError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("read the facts of the route")]
    Read(#[from] Error),
}

impl From<ReadError> for RouteError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Allowance(error) => error.into(),
            ReadError::Deadline(error) => error.into(),
            ReadError::Io(error) => error.into(),
            error @ ReadError::TooLarge => Self::Read(Error::other(error)),
        }
    }
}

impl From<TailError> for RouteError {
    fn from(error: TailError) -> Self {
        match error {
            TailError::Read(error) => ReadError::from(error).into(),
            error @ (TailError::Truncated | TailError::Compressed) => {
                Self::Read(Error::other(error))
            },
        }
    }
}

impl From<RoutingError> for RouteError {
    fn from(error: RoutingError) -> Self {
        match error {
            RoutingError::NoHolder(_)
            | RoutingError::ExitedHolder { .. }
            | RoutingError::NoSession(_) => Self::NoCourier,
            RoutingError::NoAccountHome(_) => Self::UnknownAccount,
            RoutingError::ThisMachine => Self::ThisMachine,
            RoutingError::Record(error) | RoutingError::Index(error) => error.into(),
            error => Self::Read(Error::other(error)),
        }
    }
}
