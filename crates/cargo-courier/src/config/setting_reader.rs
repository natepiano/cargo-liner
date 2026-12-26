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

/// One file, one setting or the missing settings of one file that took a default.
#[derive(Debug)]
pub(crate) enum SettingFault {
    File {
        file:   &'static str,
        reason: ConfFileError,
    },
    /// The settings of one file that have no line.
    Missing {
        file: &'static str,
        keys: Vec<String>,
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
            Self::Missing { file, keys } => match keys.as_slice() {
                [key] => write!(formatter, "{file}: {key}: the setting is missing"),
                keys => write!(
                    formatter,
                    "{file}: {} settings are missing: {}",
                    keys.len(),
                    keys.join(", ")
                ),
            },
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

    fn add_missing(&mut self, file: &'static str, key: &str) {
        let known = self.faults.iter_mut().find_map(|fault| match fault {
            SettingFault::Missing { file: name, keys } if *name == file => Some(keys),
            _ => None,
        });
        match known {
            Some(keys) => keys.push(key.to_owned()),
            None => self.faults.push(SettingFault::Missing {
                file,
                keys: vec![key.to_owned()],
            }),
        }
    }
}

/// The text of the file that a `SettingReader` opened.
enum Source {
    Known(ConfFile),
    /// The `SettingFault::File` is recorded, so no setting of the file adds a fault.
    Unreadable,
}

/// The aliases of `machines.conf`.
pub(super) enum Aliases {
    Known(Vec<MachineName>),
    /// The fault of the file or of its alias list is recorded, so no name can be compared with
    /// them.
    Unknown,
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
        self.parsed(rule.key(), |text, _| rule.parse(text))
            .unwrap_or_else(|| rule.default())
    }

    /// Gives no value where the setting cannot be used. A value that is not valid is one fault,
    /// which names its line. The missing settings of the file are one fault together.
    fn parsed<T>(
        &mut self,
        key: &str,
        parse: impl FnOnce(&str, &mut Budget) -> Result<T, SettingError>,
    ) -> Option<T> {
        let Source::Known(conf_file) = &self.source else {
            return None;
        };
        let Some(line) = conf_file.line(key, self.host) else {
            self.load.add_missing(self.file, key);
            return None;
        };
        match parse(line.value, &mut self.load.budget) {
            Ok(value) => Some(value),
            Err(reason) => {
                self.load.faults.push(SettingFault::Setting {
                    file: self.file,
                    key: line.name.to_owned(),
                    reason,
                });
                None
            },
        }
    }

    pub(super) fn aliases(&mut self) -> Aliases {
        self.parsed(MACHINE_ALIASES, |text, _| {
            text.split_ascii_whitespace()
                .map(machine_name)
                .collect::<Result<Vec<_>, _>>()
        })
        .map_or(Aliases::Unknown, Aliases::Known)
    }

    /// Reads the machine of each alias. A machine with no valid platform is not known.
    pub(super) fn machines(&mut self, aliases: &Aliases) -> Vec<Machine> {
        let names = match aliases {
            Aliases::Known(names) => names.as_slice(),
            Aliases::Unknown => &[],
        };
        names
            .iter()
            .filter_map(|name| {
                let platform = self.parsed(&format!("{name}.platform"), |text, _| match text {
                    "linux" => Ok(Platform::Linux),
                    "darwin" => Ok(Platform::Darwin),
                    _ => Err(SettingError::NotPlatform),
                })?;
                let hosts = self
                    .parsed(&format!("{name}.hosts"), |text, _| {
                        Ok(text.split_ascii_whitespace().map(host_key).collect())
                    })
                    .unwrap_or_default();
                Some(Machine {
                    name: name.clone(),
                    platform,
                    hosts,
                })
            })
            .collect()
    }

    /// Reads the machine that holds each timer. It must have one of the known `aliases`.
    pub(super) fn timer_machine(&mut self, aliases: &Aliases) -> String {
        let rule = TIMER_MACHINE;
        self.parsed(rule.key, |text, _| {
            let name = machine_name(text)?;
            match aliases {
                Aliases::Known(names) if !names.contains(&name) => Err(SettingError::NotAlias),
                Aliases::Known(_) | Aliases::Unknown => Ok(name.to_string()),
            }
        })
        .unwrap_or_else(|| rule.default())
    }

    /// Reads the zone of the user. A zone that cannot be used gives UTC.
    pub(super) fn zone(&mut self, folders: &[PathBuf]) -> Zone {
        self.parsed(ZONE_NAME, |name, budget| {
            Ok(Zone::read(name, folders, budget)?)
        })
        .unwrap_or(Zone::UTC)
    }
}

/// The form of a host name in a key: the part before the first dot, in lower case.
pub(super) fn host_key(name: &str) -> String {
    name.split('.').next().unwrap_or(name).to_ascii_lowercase()
}

fn machine_name(text: &str) -> Result<MachineName, SettingError> {
    MachineName::try_from(text).map_err(|_| SettingError::NotMachineName)
}
