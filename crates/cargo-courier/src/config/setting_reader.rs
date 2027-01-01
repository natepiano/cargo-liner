use std::error::Error;
use std::path::Path;

use super::conf_file::ConfFile;
use super::conf_file::ConfFileError;
use super::rule;
use crate::outcome;
use crate::support::limited_read::ReadError;
use crate::zone::ZoneError;
use crate::zone::ZoneFileError;

#[derive(Debug, thiserror::Error)]
#[error("missing line {0}")]
struct MissingLine(String);

#[derive(Debug, thiserror::Error)]
#[error("{context}: {cause}")]
pub(crate) struct SettingFault {
    pub(super) context: String,
    pub(super) cause:   Box<dyn Error + Send + Sync>,
}

impl SettingFault {
    pub(crate) fn short_reason(&self) -> String {
        if self.cause.is::<MissingLine>() {
            return self.to_string();
        }
        let conf = self.cause.downcast_ref::<ConfFileError>();
        let zone = self.cause.downcast_ref::<ZoneError>();
        match (conf, zone) {
            (Some(ConfFileError::Unreadable(ReadError::Io(error))), _)
            | (
                _,
                Some(ZoneError::Unusable {
                    reason: ZoneFileError::Read(ReadError::Io(error)),
                    ..
                }),
            ) => format!("{}: {}", self.context, outcome::short_io_reason(error)),
            _ => format!("{}: the setting is not valid", self.context),
        }
    }
}

pub(super) struct SettingReader<'a> {
    file:   &'static str,
    host:   &'a str,
    source: ConfFile,
}

impl<'a> SettingReader<'a> {
    pub(super) fn open(
        folder: &Path,
        file: &'static str,
        host: &'a str,
    ) -> Result<Self, SettingFault> {
        let source = ConfFile::read(&folder.join(file)).map_err(|error| SettingFault {
            context: file.to_owned(),
            cause:   error.into(),
        })?;
        Ok(Self { file, host, source })
    }

    pub(super) fn parse<T, E: Into<Box<dyn Error + Send + Sync>>>(
        &self,
        key: &str,
        rule: impl FnOnce(&str) -> Result<T, E>,
    ) -> Result<T, SettingFault> {
        let line = self
            .source
            .line(key, self.host)
            .ok_or_else(|| SettingFault {
                context: self.file.to_owned(),
                cause:   MissingLine(key.to_owned()).into(),
            })?;
        rule(line.value).map_err(|reason| SettingFault {
            context: format!("{}: {}", self.file, line.name),
            cause:   reason.into(),
        })
    }

    pub(super) fn count(&self, key: &str, max: u64) -> Result<u64, SettingFault> {
        self.parse(key, |text| rule::count(text, max))
    }

    pub(super) fn phone_command(&self) -> Result<String, SettingFault> {
        self.parse("courier.alert.phone_command", |text| {
            if text.trim().is_empty() {
                Err("the phone command is empty".to_owned())
            } else {
                Ok(text.to_owned())
            }
        })
    }

    pub(super) fn duty(&self) -> Result<String, SettingFault> {
        self.parse("courier.alert.duty", |text| {
            if text.is_empty() {
                Err("the duty is empty".to_owned())
            } else {
                Ok(text.to_owned())
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::ConfFile;
    use super::SettingReader;

    #[test]
    fn short_reason_names_the_missing_line() {
        let reader = SettingReader {
            file:   "send.conf",
            host:   "host",
            source: ConfFile::from(""),
        };
        let reason = reader.duty().err().map(|fault| fault.short_reason());
        assert_eq!(
            reason.as_deref(),
            Some("send.conf: missing line courier.alert.duty")
        );
    }
}
