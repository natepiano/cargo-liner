//! The clients that can own one history.

use crate::process::ProcessIdentity;

/// Whether a client writes both this history and another history.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum PossibleOwner {
    #[default]
    Absent,
    #[cfg(any(target_os = "linux", test))]
    Present,
}

/// Clients that write this history outside the account server.
#[derive(Default)]
pub(super) struct StandaloneOwners {
    pub(super) proven:   Vec<ProcessIdentity>,
    pub(super) possible: PossibleOwner,
}
