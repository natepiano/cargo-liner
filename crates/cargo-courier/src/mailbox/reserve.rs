//! The bytes that a delivery attempt keeps for its later steps.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use super::constants::CLAIM_BASE_BYTES;
use super::constants::CLAIM_MESSAGE_BYTES;
use super::constants::INDEX_FILE;
use super::constants::PROCESS_BYTES;
use super::constants::ROUTE_BYTES;
use super::constants::SCHEDULE_FILE;
use super::constants::SCHEDULE_HEAD_BYTES;
use super::constants::WRITE_BYTES;
use super::durable::DurableError;
use crate::config::Settings;
use crate::transport::RouteError;
use crate::transport::claude;

/// The sizes that decide how many bytes an attempt keeps. The lengths come from the metadata of the
/// files, so it reads nothing.
#[derive(Clone, Copy, Debug)]
pub(super) struct Reserve {
    /// What each process reads for its settings.
    settings:       u64,
    schedule:       u64,
    index:          u64,
    messages:       u64,
    bodies:         u64,
    /// The bytes of a check that finds the largest text.
    smallest_check: u64,
    /// The number of checks after the first one.
    later_checks:   u64,
}

impl Reserve {
    /// The reserve of a claim with `messages` messages, whose files have `bodies` bytes.
    pub(super) fn of(
        folder: &Path,
        messages: usize,
        bodies: u64,
        settings: &Settings,
    ) -> Result<Self, DurableError> {
        Ok(Self {
            settings: settings.bytes_read,
            schedule: length(&folder.join(SCHEDULE_FILE))?,
            index: length(&folder.join(INDEX_FILE))?,
            messages: messages as u64,
            bodies,
            smallest_check: claude::smallest_check(settings.batch.bytes),
            later_checks: (settings.receipts.check_offsets.len() as u64).saturating_sub(1),
        })
    }

    /// The largest number of the first messages for which `required` is at most `left`. The
    /// messages have the sizes `sizes`.
    pub(super) fn largest_group(
        &self,
        sizes: &[u64],
        left: u64,
        required: impl Fn(&Self) -> u64,
    ) -> Option<usize> {
        (1..=sizes.len())
            .rev()
            .find(|count| required(&self.group(&sizes[..*count])) <= left)
    }

    /// The group that has only the first message of `sizes`.
    pub(super) fn smallest_group(&self, sizes: &[u64]) -> Self {
        self.group(&sizes[..sizes.len().min(1)])
    }

    /// The largest group that is smaller than `sizes` and that `left` pays for after a proof with
    /// `proof` bytes. The error has what the smallest possible delivery needs.
    pub(super) fn smaller_group(
        &self,
        sizes: &[u64],
        left: u64,
        proof: u64,
    ) -> Result<usize, RouteError> {
        let too_large = |required| RouteError::ReadsTooLarge {
            allowance: left,
            required,
        };
        let whole = self.after_proof(proof);
        let Some((_, smaller)) = sizes.split_last().filter(|(_, rest)| !rest.is_empty()) else {
            return Err(too_large(whole));
        };
        let resize = self.resize();
        self.largest_group(smaller, left.saturating_sub(resize), |group| {
            group.after_proof(proof)
        })
        .ok_or_else(|| {
            let smallest = self.smallest_group(smaller).after_proof(proof);
            too_large(smallest.saturating_add(resize).min(whole))
        })
    }

    /// The group of the messages that have the sizes `sizes`.
    pub(super) fn group(&self, sizes: &[u64]) -> Self {
        Self {
            messages: sizes.len() as u64,
            bodies: sizes.iter().sum(),
            ..*self
        }
    }

    pub(super) const fn bodies(&self) -> u64 { self.bodies }

    /// The largest file of the claim.
    pub(super) const fn claim(&self) -> u64 {
        CLAIM_MESSAGE_BYTES as u64 * self.messages + CLAIM_BASE_BYTES
    }

    /// Pays for the store of the result after a check, also in one more process.
    pub(super) const fn hard(&self) -> u64 {
        self.settings
            .saturating_add(3 * self.claim() + 4 * SCHEDULE_HEAD_BYTES)
    }

    /// Pays for the return of the mail to the mailbox. Three files need one more byte to show their
    /// end.
    pub(super) const fn back(&self) -> u64 {
        self.schedule + self.index + self.claim() + SCHEDULE_HEAD_BYTES + PROCESS_BYTES + 3
    }

    /// The cost of a later check without the records of the conversation.
    pub(super) const fn start(&self) -> u64 {
        self.settings
            .saturating_add(2 * self.claim() + self.bodies + 2 * SCHEDULE_HEAD_BYTES)
    }

    /// What the read of the schedule and the index before the claim needs. The last file needs one
    /// more byte to show its end.
    pub(super) const fn records(&self) -> u64 { self.schedule + self.index + 1 }

    /// What no step before the write can use. The lengths of the records come from the time before
    /// the claim. The claim makes the records longer by its ID in each entry and by its times,
    /// which is less than the size of its own file.
    pub(super) fn before_write(&self) -> u64 { self.hard().max(self.back() + self.claim()) }

    /// What stays after the write. A group also keeps the bytes for all of its checks.
    fn keep(&self) -> u64 {
        let checks = if self.messages > 1 {
            self.start()
                .saturating_mul(self.later_checks)
                .saturating_add(self.smallest_check)
        } else {
            0
        };
        self.hard().saturating_add(checks).max(self.back())
    }

    /// What an attempt needs before its claim.
    pub(super) fn at_claim(&self) -> u64 {
        let reads = ROUTE_BYTES
            + 2 * self.bodies
            + self.schedule
            + self.claim()
            + 2 * SCHEDULE_HEAD_BYTES
            + WRITE_BYTES;
        self.keep().saturating_add(reads)
    }

    /// What an attempt needs after the proof of its route, which used `proof` bytes. The
    /// submission reads the records of the route again.
    pub(super) fn after_proof(&self, proof: u64) -> u64 {
        let reads = ROUTE_BYTES.saturating_sub(proof).max(proof)
            + self.bodies
            + self.schedule
            + self.claim()
            + SCHEDULE_HEAD_BYTES
            + WRITE_BYTES;
        self.keep().saturating_add(reads)
    }

    /// The cost of a change of the group.
    pub(super) const fn resize(&self) -> u64 {
        self.schedule + self.index + 2 * self.claim() + SCHEDULE_HEAD_BYTES
    }

    /// What an attempt needs directly before the write.
    pub(super) fn at_write(&self) -> u64 { self.keep().saturating_add(WRITE_BYTES) }

    /// The cost of a change that only the schedule has.
    pub(super) const fn schedule_change(&self) -> u64 { self.schedule + SCHEDULE_HEAD_BYTES }

    /// What the end of the claim reads when its receipt pages have `pages` bytes.
    pub(super) const fn end(&self, pages: u64) -> u64 {
        self.schedule + self.index + pages + SCHEDULE_HEAD_BYTES
    }
}

/// The length of the file `path`. An absent file has no bytes.
pub(super) fn length(path: &Path) -> Result<u64, DurableError> {
    match fs::metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
        metadata => metadata
            .map(|metadata| metadata.len())
            .map_err(DurableError::at(path)),
    }
}
