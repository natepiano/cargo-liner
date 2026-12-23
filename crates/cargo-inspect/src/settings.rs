use std::path::PathBuf;

use serde::Deserialize;

use crate::constants::PREFIX;
use crate::constants::SETTINGS;

#[derive(Deserialize)]
pub(crate) struct Settings {
    pub(crate) verify_script: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SettingsError {
    #[error("{PREFIX} set {SETTINGS} to the settings file")]
    Missing,
    #[error("{PREFIX} {path}: {source}")]
    Read {
        path:   PathBuf,
        source: std::io::Error,
    },
    #[error("{PREFIX} {path}: {source}")]
    Invalid {
        path:   PathBuf,
        source: toml::de::Error,
    },
    #[error("{PREFIX} verify_script is not a file: {0}")]
    Script(PathBuf),
}

pub(crate) fn load() -> Result<Settings, SettingsError> {
    let path = PathBuf::from(std::env::var_os(SETTINGS).ok_or(SettingsError::Missing)?);
    let contents = std::fs::read_to_string(&path).map_err(|source| SettingsError::Read {
        path: path.clone(),
        source,
    })?;
    let settings: Settings =
        toml::from_str(&contents).map_err(|source| SettingsError::Invalid { path, source })?;
    if !settings.verify_script.is_file() {
        return Err(SettingsError::Script(settings.verify_script));
    }
    Ok(settings)
}
