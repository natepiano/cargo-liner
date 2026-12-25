//! The failure of the search for a route.

use std::io::Error;

use crate::bounded::ReadError;
use crate::bounded::file_tail::TailError;
use crate::budget::AllowanceError;
use crate::budget::DeadlineError;
use crate::constants::HomeError;
use crate::identity::Family;

/// Why no route is proved. Nothing went to the recipient.
#[expect(dead_code, reason = "first user: the Codex route")]
#[derive(Debug, thiserror::Error)]
pub(crate) enum RouteError {
    #[error("the {0} route is off")]
    Off(Family),
    #[error("the route is not built")]
    NotBuilt,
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
    #[error("no server is proved to own the conversation")]
    NoServer,
    #[error("more than one server can own the conversation")]
    SeveralOwners,
    #[error("the server refused the connection")]
    ServerRefused,
    #[error("the recipient takes no direct mail")]
    RecipientRefused,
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
