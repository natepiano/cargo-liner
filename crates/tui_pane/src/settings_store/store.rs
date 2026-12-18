use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use thiserror::Error;
use toml::Table;

use super::SettingsRegistry;
use super::constants::DEFAULT_SETTINGS_APP_ID;
use super::constants::DEFAULT_SETTINGS_FILE_NAME;
use crate::toasts;
use crate::toasts::ToastSettings;

/// Error returned by settings load, validation, and save operations.
#[derive(Debug, Error)]
pub enum SettingsError {
    /// The application rejected the settings table.
    #[error("{0}")]
    Validation(String),
    /// Reading or writing the settings file failed.
    #[error("settings I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// Parsing TOML failed.
    #[error("settings TOML parse failed: {0}")]
    Parse(#[from] toml::de::Error),
    /// Serializing TOML failed.
    #[error("settings TOML serialize failed: {0}")]
    Serialize(#[from] toml::ser::Error),
    /// A setting value failed validation.
    #[error("invalid setting {section}.{key}: {message}")]
    Invalid {
        /// TOML table name.
        section: String,
        /// TOML key name.
        key:     String,
        /// Human-readable validation message.
        message: String,
    },
}

/// Settings file identity and optional explicit path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsFileSpec {
    /// Application id used under the OS config directory.
    pub app_id:    &'static str,
    /// Settings file name inside the application config directory.
    pub file_name: &'static str,
    /// Explicit path override for tests or custom launchers.
    pub path:      Option<PathBuf>,
}

impl SettingsFileSpec {
    /// Build a settings-file spec.
    #[must_use]
    pub const fn new(app_id: &'static str, file_name: &'static str) -> Self {
        Self {
            app_id,
            file_name,
            path: None,
        }
    }

    /// Build a settings-file spec pinned to `path`.
    #[must_use]
    pub fn with_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Join the OS configuration directory and the application ID.
    #[must_use]
    pub fn app_directory(platform_directory: &Path, app_id: &str) -> PathBuf {
        platform_directory.join(app_id)
    }

    /// Resolve the file path.
    #[must_use]
    pub fn resolved_path(&self) -> Option<PathBuf> {
        if let Some(path) = &self.path {
            return Some(path.clone());
        }
        dirs::config_dir()
            .map(|path_buf| Self::app_directory(&path_buf, self.app_id).join(self.file_name))
    }
}

impl Default for SettingsFileSpec {
    fn default() -> Self { Self::new(DEFAULT_SETTINGS_APP_ID, DEFAULT_SETTINGS_FILE_NAME) }
}

/// Framework settings store loaded before app construction.
pub struct SettingsStore {
    spec:       SettingsFileSpec,
    path:       Option<PathBuf>,
    registry:   SettingsRegistry,
    table:      Table,
    save_state: SettingsSaveState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SettingsSaveState {
    Dirty,
    #[default]
    Clean,
}

impl SettingsSaveState {
    const fn is_dirty(self) -> bool { matches!(self, Self::Dirty) }
}

/// Settings produced by [`SettingsStore::load_for_startup`].
pub struct LoadedSettings {
    /// Store installed into [`Framework`](crate::Framework).
    pub store:          SettingsStore,
    /// Framework-owned toast settings.
    pub toast_settings: ToastSettings,
}

/// Settings reloaded from an existing [`SettingsStore`].
pub struct ReloadedSettings {
    /// Framework-owned toast settings loaded from disk.
    pub toast_settings: ToastSettings,
}

impl SettingsStore {
    /// Load settings and return the startup handoff.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsError`] when the settings file cannot be read
    /// or parsed, or when a registered setting fails validation.
    pub fn load_for_startup(
        spec: SettingsFileSpec,
        registry: SettingsRegistry,
    ) -> Result<LoadedSettings, SettingsError> {
        let path = spec.resolved_path();
        let table = read_settings_table(path.as_deref())?;
        let toast_settings = ToastSettings::from_table(&table)?;
        let settings_store = Self {
            spec,
            path,
            registry,
            table,
            save_state: SettingsSaveState::Clean,
        };
        Ok(LoadedSettings {
            store: settings_store,
            toast_settings,
        })
    }

    /// Empty settings store for frameworks constructed before a
    /// settings file is installed.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            spec:       SettingsFileSpec::default(),
            path:       None,
            registry:   SettingsRegistry::new(),
            table:      Table::new(),
            save_state: SettingsSaveState::Clean,
        }
    }

    /// Borrow the settings file spec.
    #[must_use]
    pub const fn spec(&self) -> &SettingsFileSpec { &self.spec }

    /// Borrow the resolved path, if any.
    #[must_use]
    pub fn path(&self) -> Option<&Path> { self.path.as_deref() }

    /// Borrow registered app settings.
    #[must_use]
    pub const fn registry(&self) -> &SettingsRegistry { &self.registry }

    /// Borrow the in-memory settings TOML table.
    #[must_use]
    pub const fn table(&self) -> &Table { &self.table }

    /// Mutably borrow the in-memory settings TOML table and mark it dirty.
    pub const fn table_mut(&mut self) -> &mut Table {
        self.save_state = SettingsSaveState::Dirty;
        &mut self.table
    }

    /// Replace the in-memory settings TOML table.
    pub fn replace_table(&mut self, table: Table) {
        self.table = table;
        self.save_state = SettingsSaveState::Dirty;
    }

    /// Reload app and framework settings from the store's configured path.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsError`] when the file cannot be read or
    /// parsed, or when a registered setting fails validation.
    pub fn load_current(&mut self) -> Result<ReloadedSettings, SettingsError> {
        let table = read_settings_table(self.path.as_deref())?;
        let toast_settings = ToastSettings::from_table(&table)?;
        self.table = table;
        self.save_state = SettingsSaveState::Clean;
        Ok(ReloadedSettings { toast_settings })
    }

    /// Reload app and framework settings from a specific file path and
    /// make that path the store's current save/reload target.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsError`] when the file cannot be read or
    /// parsed, or when a registered setting fails validation.
    pub fn load_from_path(
        &mut self,
        path: impl Into<PathBuf>,
    ) -> Result<ReloadedSettings, SettingsError> {
        let path = path.into();
        let table = read_settings_table(Some(path.as_path()))?;
        let toast_settings = ToastSettings::from_table(&table)?;
        self.spec.path = Some(path.clone());
        self.path = Some(path);
        self.table = table;
        self.save_state = SettingsSaveState::Clean;
        Ok(ReloadedSettings { toast_settings })
    }

    /// Load settings and validate the application table.
    ///
    /// # Errors
    ///
    /// A load error leaves the store unchanged. If validation fails, keep the
    /// new path and mark the previous table dirty so the next save restores it.
    pub fn reload_validated<T>(
        &mut self,
        path: impl Into<PathBuf>,
        validate: impl FnOnce(&Table) -> Result<T, String>,
    ) -> Result<(ReloadedSettings, T), SettingsError> {
        let previous = self.table.clone();
        let settings = self.load_from_path(path)?;
        match validate(&self.table) {
            Ok(value) => Ok((settings, value)),
            Err(error) => {
                self.replace_table(previous);
                Err(SettingsError::Validation(error))
            },
        }
    }

    /// Whether settings have unsaved in-memory changes.
    #[must_use]
    pub const fn is_dirty(&self) -> bool { self.save_state.is_dirty() }

    /// Mark the store dirty after a framework-owned setting changes.
    pub const fn mark_dirty(&mut self) { self.save_state = SettingsSaveState::Dirty; }

    /// Save the in-memory settings TOML table to disk.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsError`] if serialization or writing fails.
    pub fn save(&mut self) -> Result<(), SettingsError> {
        toasts::remove_legacy_toast_keys(&mut self.table);
        let Some(path) = &self.path else {
            self.save_state = SettingsSaveState::Clean;
            return Ok(());
        };
        if let Some(parent_path) = path.parent() {
            fs::create_dir_all(parent_path)?;
        }
        let text = toml::to_string_pretty(&self.table)?;
        fs::write(path, text)?;
        self.save_state = SettingsSaveState::Clean;
        Ok(())
    }
}

impl Default for SettingsStore {
    fn default() -> Self { Self::empty() }
}

fn read_settings_table(path: Option<&Path>) -> Result<Table, SettingsError> {
    let Some(path) = path else {
        return Ok(Table::new());
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Table::new()),
        Err(err) => return Err(SettingsError::Io(err)),
    };
    let table = toml::from_str::<Table>(&text)?;
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_reload_keeps_new_path_and_marks_old_table_dirty()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("settings.toml");
        let mut store = SettingsStore::empty();
        fs::write(&path, "value = 1")?;
        let (_, value) = store.reload_validated(&path, |table| Ok(table["value"].clone()))?;
        assert!(!store.is_dirty());
        let next = directory.path().join("next.toml");
        fs::write(&next, "value = 2")?;
        let result = store.reload_validated(&next, |_| Err::<(), _>("rejected".to_owned()));
        assert!(matches!(result, Err(SettingsError::Validation(_))));
        assert_eq!(store.path(), Some(next.as_path()));
        assert_eq!(store.table()["value"], value);
        assert!(store.is_dirty());
        Ok(())
    }
}
