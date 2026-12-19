#[cfg(test)]
use std::cell::RefCell;
use std::ffi::OsString;
use std::path::PathBuf;

use tui_pane::SettingsFileSpec;

use crate::constants::APP_NAME;
use crate::constants::CONFIG_FILE;
use crate::constants::CONFIG_ROOT_OVERRIDE_ENV;

/// The filesystem root Cargo Port uses for its user-owned configuration.
///
/// An explicit empty `CARGO_PORT_CONFIG_DIR` is not equivalent to an unset
/// override. Keeping that state distinct prevents startup from reading or
/// writing the user's normal configuration after a malformed override.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CargoPortConfigurationPathResolution {
    /// A configuration root or one of its fixed children is available.
    Resolved(PathBuf),
    /// The operating system did not expose a configuration directory.
    PlatformDirectoryUnavailable,
    /// `CARGO_PORT_CONFIG_DIR` was present but contained no path.
    InvalidEmptyOverride,
}

impl CargoPortConfigurationPathResolution {
    /// Resolve one fixed configuration child without collapsing failure states.
    pub(crate) fn child(&self, child_name: &str) -> Self {
        match self {
            Self::Resolved(root) => Self::Resolved(root.join(child_name)),
            Self::PlatformDirectoryUnavailable => Self::PlatformDirectoryUnavailable,
            Self::InvalidEmptyOverride => Self::InvalidEmptyOverride,
        }
    }

    /// Convert at an API boundary that only accepts an optional filesystem
    /// path. Cargo Port keeps the richer state until that boundary so an
    /// invalid override cannot be mistaken for a platform lookup failure.
    pub(crate) fn into_external_path(self) -> Option<PathBuf> {
        match self {
            Self::Resolved(path) => Some(path),
            Self::PlatformDirectoryUnavailable | Self::InvalidEmptyOverride => None,
        }
    }
}

/// Resolve the one supported Cargo Port configuration root.
pub(crate) fn cargo_port_configuration_root() -> CargoPortConfigurationPathResolution {
    resolve_configuration_root(
        std::env::var_os(CONFIG_ROOT_OVERRIDE_ENV),
        dirs::config_dir(),
    )
}

fn resolve_configuration_root(
    configuration_root_override: Option<OsString>,
    platform_configuration_directory: Option<PathBuf>,
) -> CargoPortConfigurationPathResolution {
    match configuration_root_override {
        Some(configuration_root_override) if configuration_root_override.is_empty() => {
            CargoPortConfigurationPathResolution::InvalidEmptyOverride
        },
        Some(configuration_root_override) => CargoPortConfigurationPathResolution::Resolved(
            PathBuf::from(configuration_root_override),
        ),
        None => platform_configuration_directory.map_or(
            CargoPortConfigurationPathResolution::PlatformDirectoryUnavailable,
            |platform_configuration_directory| {
                CargoPortConfigurationPathResolution::Resolved(SettingsFileSpec::app_directory(
                    &platform_configuration_directory,
                    APP_NAME,
                ))
            },
        ),
    }
}

/// Resolve Cargo Port's `config.toml` without treating an invalid override as
/// the normal per-user configuration directory.
pub(crate) fn config_path() -> CargoPortConfigurationPathResolution {
    #[cfg(test)]
    {
        let test_path_override = CONFIG_PATH_OVERRIDE.with(|slot| slot.borrow().clone());
        resolve_configuration_child_path(
            test_path_override,
            std::env::var_os(CONFIG_ROOT_OVERRIDE_ENV),
            dirs::config_dir(),
            CONFIG_FILE,
        )
    }
    #[cfg(not(test))]
    {
        cargo_port_configuration_root().child(CONFIG_FILE)
    }
}

#[cfg(test)]
#[derive(Clone)]
enum ConfigPathOverrideState {
    Ambient,
    Installed(PathBuf),
}

#[cfg(test)]
thread_local! {
    static CONFIG_PATH_OVERRIDE: RefCell<ConfigPathOverrideState> = const {
        RefCell::new(ConfigPathOverrideState::Ambient)
    };
}

#[cfg(test)]
pub(crate) struct ConfigPathOverrideGuard {
    previous: ConfigPathOverrideState,
}

#[cfg(test)]
impl Drop for ConfigPathOverrideGuard {
    fn drop(&mut self) {
        let previous = std::mem::replace(&mut self.previous, ConfigPathOverrideState::Ambient);
        CONFIG_PATH_OVERRIDE.with(|slot| *slot.borrow_mut() = previous);
    }
}

#[cfg(test)]
fn resolve_configuration_child_path(
    test_path_override: ConfigPathOverrideState,
    configuration_root_override: Option<OsString>,
    platform_configuration_directory: Option<PathBuf>,
    child_name: &str,
) -> CargoPortConfigurationPathResolution {
    match test_path_override {
        ConfigPathOverrideState::Ambient => resolve_configuration_root(
            configuration_root_override,
            platform_configuration_directory,
        )
        .child(child_name),
        ConfigPathOverrideState::Installed(path) => {
            CargoPortConfigurationPathResolution::Resolved(path)
        },
    }
}

#[cfg(test)]
pub(crate) fn override_config_path_for_test(path: PathBuf) -> ConfigPathOverrideGuard {
    let previous =
        CONFIG_PATH_OVERRIDE.with(|slot| slot.replace(ConfigPathOverrideState::Installed(path)));
    ConfigPathOverrideGuard { previous }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::KEYMAP_FILE;

    #[test]
    fn configuration_root_uses_the_explicit_override_directly() {
        let resolution = resolve_configuration_root(
            Some(OsString::from("/disposable/cargo-port")),
            Some(PathBuf::from("/user/config")),
        );
        assert_eq!(
            resolution,
            CargoPortConfigurationPathResolution::Resolved(PathBuf::from("/disposable/cargo-port"))
        );
        assert_eq!(
            resolution.child(CONFIG_FILE),
            CargoPortConfigurationPathResolution::Resolved(PathBuf::from(
                "/disposable/cargo-port/config.toml"
            ))
        );
    }

    #[test]
    fn empty_configuration_root_override_does_not_use_the_platform_directory() {
        assert_eq!(
            resolve_configuration_root(Some(OsString::new()), Some(PathBuf::from("/user/config"))),
            CargoPortConfigurationPathResolution::InvalidEmptyOverride
        );
    }

    #[test]
    fn absent_configuration_root_override_preserves_the_platform_root() {
        assert_eq!(
            resolve_configuration_root(None, Some(PathBuf::from("/user/config"))),
            CargoPortConfigurationPathResolution::Resolved(PathBuf::from(
                "/user/config/cargo-port"
            ))
        );
        assert_eq!(
            resolve_configuration_root(None, None),
            CargoPortConfigurationPathResolution::PlatformDirectoryUnavailable
        );
    }

    #[test]
    fn configuration_path_family_keeps_one_explicit_root_and_fails_closed() {
        let explicit_root = Some(OsString::from("/disposable/cargo-port"));
        let platform_root = Some(PathBuf::from("/user/config"));
        let config = resolve_configuration_child_path(
            ConfigPathOverrideState::Ambient,
            explicit_root.clone(),
            platform_root.clone(),
            CONFIG_FILE,
        );
        let keymap = resolve_configuration_child_path(
            ConfigPathOverrideState::Ambient,
            explicit_root.clone(),
            platform_root.clone(),
            KEYMAP_FILE,
        );
        let themes = resolve_configuration_child_path(
            ConfigPathOverrideState::Ambient,
            explicit_root,
            platform_root,
            "themes",
        );
        assert_eq!(
            config,
            CargoPortConfigurationPathResolution::Resolved(PathBuf::from(
                "/disposable/cargo-port/config.toml"
            ))
        );
        assert_eq!(
            keymap,
            CargoPortConfigurationPathResolution::Resolved(PathBuf::from(
                "/disposable/cargo-port/keymap.toml"
            ))
        );
        assert_eq!(
            themes,
            CargoPortConfigurationPathResolution::Resolved(PathBuf::from(
                "/disposable/cargo-port/themes"
            ))
        );

        for child_name in [CONFIG_FILE, KEYMAP_FILE, "themes"] {
            assert_eq!(
                resolve_configuration_child_path(
                    ConfigPathOverrideState::Ambient,
                    Some(OsString::new()),
                    Some(PathBuf::from("/user/config")),
                    child_name,
                ),
                CargoPortConfigurationPathResolution::InvalidEmptyOverride
            );
        }
    }

    #[test]
    fn test_configuration_path_override_precedes_an_ambient_explicit_root() {
        assert_eq!(
            resolve_configuration_child_path(
                ConfigPathOverrideState::Installed(PathBuf::from("/test-fixture/config.toml")),
                Some(OsString::from("/ambient/cargo-port")),
                Some(PathBuf::from("/user/config")),
                CONFIG_FILE,
            ),
            CargoPortConfigurationPathResolution::Resolved(PathBuf::from(
                "/test-fixture/config.toml"
            ))
        );
    }

    #[test]
    fn nested_configuration_path_overrides_restore_previous_paths() {
        let ambient_path = config_path();
        let outer_path = PathBuf::from("/test-fixture/outer.toml");
        let inner_path = PathBuf::from("/test-fixture/inner.toml");
        let outer_override = override_config_path_for_test(outer_path.clone());
        let inner_override = override_config_path_for_test(inner_path.clone());
        assert_eq!(
            config_path(),
            CargoPortConfigurationPathResolution::Resolved(inner_path)
        );
        drop(inner_override);
        assert_eq!(
            config_path(),
            CargoPortConfigurationPathResolution::Resolved(outer_path)
        );
        drop(outer_override);
        assert_eq!(config_path(), ambient_path);
    }
}
