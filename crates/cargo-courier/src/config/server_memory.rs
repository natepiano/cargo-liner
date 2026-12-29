//! The memory limits of a server and its slice.

use super::constants::ALL_SERVERS_MEMORY_MIB;
use super::constants::MIB;
use super::constants::SERVER_MEMORY_MIB;
#[cfg(target_os = "linux")]
use super::constants::SERVER_TASKS;
use super::constants::SLICE_RESERVE_MIB;
use super::rule::RelatedRule;

/// Each limit is a whole number of MiB. `Settings::load` ensures that the slice holds one server
/// and the reserve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ServerMemory {
    server: u64,
    slice:  u64,
}

impl ServerMemory {
    pub(super) const fn new(server_mib: u64, slice_mib: u64) -> Self {
        Self {
            server: server_mib * MIB,
            slice:  slice_mib * MIB,
        }
    }

    pub(super) const fn check_fit(self) -> Result<(), RelatedRule> {
        if self.slice.saturating_sub(SLICE_RESERVE_MIB * MIB) < self.server {
            Err(RelatedRule::ServerFitsSlice)
        } else {
            Ok(())
        }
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
            let memory = Self::new(SERVER_MEMORY_MIB.default, ALL_SERVERS_MEMORY_MIB.default);
            assert!(memory.check_fit().is_ok());
            memory
        }
    }
}

#[test]
fn the_slice_reserves_memory_before_it_counts_servers() {
    for (server, slice, expected) in [
        (128, 544, Ok(4)),
        (128, 543, Ok(3)),
        (128, 288, Ok(2)),
        (128, 287, Ok(1)),
        (128, 160, Ok(1)),
        (64, 288, Ok(4)),
        (160, 480, Ok(2)),
        (128, 159, Err(RelatedRule::ServerFitsSlice)),
        (128, 1, Err(RelatedRule::ServerFitsSlice)),
    ] {
        let memory = ServerMemory::new(server, slice);
        assert_eq!(
            memory.check_fit(),
            expected.map(|_| ()),
            "{server} / {slice}"
        );
        #[cfg(target_os = "linux")]
        if let Ok(places) = expected {
            assert_eq!(memory.places(), places, "{server} / {slice}");
        }
    }
    #[cfg(target_os = "linux")]
    {
        let defaults = ServerMemory::default();
        assert_eq!(defaults.places(), 2);
        assert_eq!(defaults.slice_tasks(), 512);
    }
}
