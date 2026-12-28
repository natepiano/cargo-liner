//! Required times for urgent mail, recipient searches and receipt checks.

use std::path::Path;
use std::time::Duration;

use super::conf_file::ConfFile;
use super::constants::FAST_KEY;
use super::constants::FAST_LIMITS;
use super::constants::SHORT_KEY;
use super::constants::SHORT_LIMITS;
use super::constants::WAITS_FILE;
use super::rule;
use crate::budget::Budget;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub(crate) struct WaitFault(String);

#[derive(Debug)]
pub(crate) struct WaitSettings {
    /// The total time for one urgent message.
    pub(crate) short: Result<Duration, WaitFault>,
    /// The time for one receipt read or a full search for a local Claude conversation.
    pub(crate) fast:  Result<Duration, WaitFault>,
}

impl WaitSettings {
    pub(super) fn load(directory: &Path, host: &str, budget: &mut Budget) -> Self {
        let file = ConfFile::read(&directory.join(WAITS_FILE), budget);
        let read = |key: &str, limits| {
            let file = file
                .as_ref()
                .map_err(|error| WaitFault(format!("{WAITS_FILE}: {error}")))?;
            let line = file
                .line(key, host)
                .ok_or_else(|| WaitFault(format!("{WAITS_FILE}: {key}: the setting is missing")))?;
            rule::seconds(line.value, limits).map_err(|error| {
                WaitFault(format!(
                    "{WAITS_FILE} line {}: {}: {error}",
                    line.number, line.name
                ))
            })
        };
        Self {
            short: read(SHORT_KEY, SHORT_LIMITS),
            fast:  read(FAST_KEY, FAST_LIMITS),
        }
    }

    pub(crate) fn faults(&self) -> impl Iterator<Item = &WaitFault> {
        [&self.short, &self.fast]
            .into_iter()
            .filter_map(|time| time.as_ref().err())
    }
}
