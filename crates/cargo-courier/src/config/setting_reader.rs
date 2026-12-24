//! The reader of the settings in one file, which records each fault.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::Path;
use std::path::PathBuf;

use super::Machine;
use super::Platform;
use super::conf_file::ConfFile;
use super::conf_file::ConfFileError;
use super::constants::LOAD_BYTES;
use super::constants::MACHINE_ALIASES;
use super::constants::TIMER_MACHINE;
use super::constants::ZONE_NAME;
use super::rule::Rule;
use super::rule::SettingError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::constants::LONGEST_DEADLINE;
use crate::identity::MachineName;
use crate::zone::Zone;

/// One file or one setting that took a default.
#[derive(Debug)]
pub(crate) enum SettingFault {
    File {
        file:   &'static str,
        reason: ConfFileError,
    },
    Setting {
        file:   &'static str,
        key:    String,
        reason: SettingError,
    },
}

impl Display for SettingFault {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { file, reason } => write!(formatter, "{file}: {reason}"),
            Self::Setting { file, key, reason } => write!(formatter, "{file}: {key}: {reason}"),
        }
    }
}

/// What the reads of all settings files share. An attempt has its own `Budget` later.
pub(super) struct LoadState {
    pub(super) budget: Budget,
    pub(super) faults: Vec<SettingFault>,
}

impl LoadState {
    pub(super) fn new() -> Self {
        Self {
            budget: Budget {
                reads:    ReadAllowance::new(LOAD_BYTES),
                deadline: Deadline::after(LONGEST_DEADLINE),
            },
            faults: Vec::new(),
        }
    }
}

/// The text of the file that a `SettingReader` opened.
enum Source {
    Known(ConfFile),
    /// The `SettingFault::File` is recorded, so no setting of the file adds a fault.
    Unreadable,
}

/// Reads the settings of one file on one host.
pub(super) struct SettingReader<'a> {
    file:   &'static str,
    host:   &'a str,
    source: Source,
    load:   &'a mut LoadState,
}

impl<'a> SettingReader<'a> {
    pub(super) fn open(
        directory: &Path,
        file: &'static str,
        host: &'a str,
        load: &'a mut LoadState,
    ) -> Self {
        let source = match ConfFile::read(&directory.join(file), &mut load.budget) {
            Ok(conf_file) => Source::Known(conf_file),
            Err(reason) => {
                load.faults.push(SettingFault::File { file, reason });
                Source::Unreadable
            },
        };
        Self {
            file,
            host,
            source,
            load,
        }
    }

    pub(super) fn read<R: Rule>(&mut self, rule: &R) -> R::Value {
        self.parsed(rule.key(), |text| rule.parse(text))
            .unwrap_or_else(|| rule.default())
    }

    /// Gives no value and records one fault where the setting cannot be used.
    fn parsed<T>(
        &mut self,
        key: &str,
        parse: impl FnOnce(&str) -> Result<T, SettingError>,
    ) -> Option<T> {
        let Source::Known(conf_file) = &self.source else {
            return None;
        };
        let value = conf_file
            .value(key, self.host)
            .ok_or(SettingError::Missing)
            .and_then(parse);
        match value {
            Ok(value) => Some(value),
            Err(reason) => {
                self.add_fault(key, reason);
                None
            },
        }
    }

    fn add_fault(&mut self, key: &str, reason: SettingError) {
        self.load.faults.push(SettingFault::Setting {
            file: self.file,
            key: key.to_owned(),
            reason,
        });
    }

    /// Reads each alias. A machine with no valid platform is not known.
    pub(super) fn machines(&mut self) -> Vec<Machine> {
        let names = self
            .parsed(MACHINE_ALIASES, |text| {
                text.split_ascii_whitespace()
                    .map(|name| {
                        MachineName::try_from(name).map_err(|_| SettingError::NotMachineName)
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_default();
        names
            .into_iter()
            .filter_map(|name| {
                let platform = self.parsed(&format!("{name}.platform"), |text| match text {
                    "linux" => Ok(Platform::Linux),
                    "darwin" => Ok(Platform::Darwin),
                    _ => Err(SettingError::NotPlatform),
                })?;
                let hosts = self
                    .parsed(&format!("{name}.hosts"), |text| {
                        Ok(text.split_ascii_whitespace().map(host_key).collect())
                    })
                    .unwrap_or_default();
                Some(Machine {
                    name,
                    platform,
                    hosts,
                })
            })
            .collect()
    }

    /// Reads the machine that holds each timer. It must be a known machine.
    pub(super) fn timer_machine(&mut self, known: &[Machine]) -> String {
        let rule = TIMER_MACHINE;
        self.parsed(rule.key, |text| {
            known
                .iter()
                .map(|machine| machine.name.to_string())
                .find(|name| name == text)
                .ok_or(SettingError::NotAlias)
        })
        .unwrap_or_else(|| rule.default())
    }

    /// Reads the zone of the user. A zone that cannot be used gives UTC.
    pub(super) fn zone(&mut self, folders: &[PathBuf]) -> Zone {
        let Some(name) = self.parsed(ZONE_NAME, |name| Ok(name.to_owned())) else {
            return Zone::UTC;
        };
        Zone::read(&name, folders, &mut self.load.budget).unwrap_or_else(|error| {
            self.add_fault(ZONE_NAME, error.into());
            Zone::UTC
        })
    }
}

/// The form of a host name in a key: the part before the first dot, in lower case.
pub(super) fn host_key(name: &str) -> String {
    name.split('.').next().unwrap_or(name).to_ascii_lowercase()
}
