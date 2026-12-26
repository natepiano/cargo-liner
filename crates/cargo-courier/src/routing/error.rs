//! Why the routing index gives no recipient or duty holder.

use super::duty::Duty;
use super::staff_index::IndexError;
use crate::bounded::ReadError;
use crate::constants::HomeError;
use crate::identity::Family;
use crate::identity::IdentityError;
use crate::identity::MachineName;
use crate::identity::StaffId;
use crate::outcome::Outcome;

/// Why no recipient, sender or duty holder is known.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RoutingError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("the staff record: {0}")]
    Record(ReadError),
    #[error("the staff index: {0}")]
    Index(ReadError),
    #[error("the staff index cannot be built")]
    Build(#[from] IndexError),
    #[error("the staff record has no index; run `cargo-courier staff-index build`")]
    NoIndex,
    #[error("no staff member has the address `{0}`")]
    Unknown(String),
    #[error("no staff member holds the duty `{0}`")]
    NoHolder(Duty),
    #[error("`{key}` is more than one staff member, for example {}", .candidates.join(", "))]
    Ambiguous {
        key:        String,
        /// `staff:<id>` and the kind of the first rows.
        candidates: Vec<String>,
    },
    #[error("the staff index does not fit the staff record; build it again")]
    StaleIndex,
    #[error("`{0}` is a worker; use send.py")]
    Worker(StaffId),
    #[error("the staff record gives no agent family for `{0}`")]
    NoFamily(StaffId),
    #[error("the staff record gives no valid `delivery_generation` for `{0}`")]
    NoGeneration(StaffId),
    #[error("the staff record gives no `current_session` for `{0}`")]
    NoSession(StaffId),
    #[error("`{staff_id}` holds the duty `{duty}` and is `exited`")]
    ExitedHolder { duty: Duty, staff_id: StaffId },
    #[error("`{staff_id}` holds the duty `{duty}`, but its agent family is {family}")]
    WrongFamily {
        duty:     Duty,
        staff_id: StaffId,
        family:   Family,
    },
    #[error("the staff record gives no `home` for `{0}`")]
    NoAccountHome(StaffId),
    #[error("the staff record gives no known machine for `{0}`")]
    NoMachine(StaffId),
    #[error("`machines.conf` has no alias for this machine")]
    ThisMachine,
    #[error("`machines.conf` has no machine `{0}`")]
    UnknownMachine(MachineName),
    #[error("`{address}` is on `{machine}`")]
    OtherMachine {
        address: String,
        machine: MachineName,
    },
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

impl RoutingError {
    /// A record that cannot be read says nothing about the address, so it is no refusal.
    pub(crate) const fn outcome(&self) -> Outcome {
        match self {
            Self::Home(_)
            | Self::Record(_)
            | Self::Index(_)
            | Self::Build(_)
            | Self::NoIndex
            | Self::StaleIndex => Outcome::Failed,
            Self::Unknown(_)
            | Self::NoHolder(_)
            | Self::Ambiguous { .. }
            | Self::Worker(_)
            | Self::NoFamily(_)
            | Self::NoGeneration(_)
            | Self::NoSession(_)
            | Self::ExitedHolder { .. }
            | Self::WrongFamily { .. }
            | Self::NoAccountHome(_)
            | Self::NoMachine(_)
            | Self::ThisMachine
            | Self::UnknownMachine(_)
            | Self::OtherMachine { .. }
            | Self::Identity(_) => Outcome::Refused,
        }
    }
}
