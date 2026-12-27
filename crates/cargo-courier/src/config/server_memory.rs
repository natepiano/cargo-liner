//! The memory limits of a server and its slice.

use super::constants::ALL_SERVERS_MEMORY_MIB;
use super::constants::MIB;
use super::constants::SERVER_MEMORY_MIB;
#[cfg(target_os = "linux")]
use super::constants::SERVER_TASKS;
use super::constants::SLICE_RESERVE_MIB;
use super::rule::RelatedRule;

/// The slice holds at least one server and the reserve. Each limit is a whole number of MiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ServerMemory {
    server: u64,
    slice:  u64,
}

impl ServerMemory {
    pub(super) const fn new(server_mib: u64, slice_mib: u64) -> Result<Self, RelatedRule> {
        if server_mib == 0
            || slice_mib.saturating_sub(SLICE_RESERVE_MIB) < server_mib
            || slice_mib > u64::MAX / MIB
        {
            return Err(RelatedRule::ServerFitsSlice);
        }
        Ok(Self {
            server: server_mib * MIB,
            slice:  slice_mib * MIB,
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) const fn server_bytes(self) -> u64 { self.server }

    #[cfg(target_os = "linux")]
    pub(crate) const fn slice_bytes(self) -> u64 { self.slice }

    #[cfg(target_os = "linux")]
    pub(crate) const fn slice_tasks(self) -> u64 { self.places() * SERVER_TASKS }

    /// Reserve memory for file pages of ended servers and temporary use above a limit.
    #[cfg(target_os = "linux")]
    pub(crate) const fn places(self) -> u64 { (self.slice - SLICE_RESERVE_MIB * MIB) / self.server }
}

impl Default for ServerMemory {
    fn default() -> Self {
        const {
            assert!(Self::new(SERVER_MEMORY_MIB.default, ALL_SERVERS_MEMORY_MIB.default).is_ok());
        }
        Self {
            server: SERVER_MEMORY_MIB.default * MIB,
            slice:  ALL_SERVERS_MEMORY_MIB.default * MIB,
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_slice_reserves_memory_before_it_counts_servers() {
    for (server, slice, expected) in [
        (128, 544, Ok(4)),
        (128, 543, Ok(3)),
        (128, 160, Ok(1)),
        (64, 288, Ok(4)),
        (160, 480, Ok(2)),
        (128, 159, Err(RelatedRule::ServerFitsSlice)),
        (0, 544, Err(RelatedRule::ServerFitsSlice)),
    ] {
        assert_eq!(
            ServerMemory::new(server, slice).map(ServerMemory::places),
            expected,
            "{server} / {slice}"
        );
    }
    let defaults = ServerMemory::default();
    assert_eq!(defaults.places(), 4);
    assert_eq!(defaults.slice_tasks(), 1_024);
}
