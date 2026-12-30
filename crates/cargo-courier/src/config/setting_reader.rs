use std::path::Path;

use super::conf_file::ConfFile;
use super::rule;

#[derive(Debug, thiserror::Error)]
#[error("{file}: {detail}")]
pub(crate) struct SettingFault {
    pub(super) file:   &'static str,
    pub(super) detail: String,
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
            file,
            detail: error.to_string(),
        })?;
        Ok(Self { file, host, source })
    }

    pub(super) fn parse<T>(
        &self,
        key: &str,
        rule: impl FnOnce(&str) -> Result<T, String>,
    ) -> Result<T, SettingFault> {
        let line = self
            .source
            .line(key, self.host)
            .ok_or_else(|| SettingFault {
                file:   self.file,
                detail: format!("missing line {key}"),
            })?;
        rule(line.value).map_err(|reason| SettingFault {
            file:   self.file,
            detail: format!("{}: {reason}", line.name),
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
