//! Reads and checks the settings file of the service.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;
use toml::Table;

use crate::measure::MeasureLimits;
use crate::roots;
use crate::roots::RootConfig;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    roots:             Vec<RootConfig>,
    measure:           Table,
    settle_seconds:    Seconds,
    refresh_seconds:   Seconds,
    runtime_directory: PathBuf,
}

/// A number of seconds in the settings file.
#[derive(Deserialize)]
#[serde(untagged)]
enum Seconds {
    Whole(u64),
    Fraction(f64),
}

impl Seconds {
    fn positive(self) -> Option<Duration> {
        match self {
            Self::Whole(value) => Some(Duration::from_secs(value)),
            Self::Fraction(value) => Duration::try_from_secs_f64(value).ok(),
        }
        .filter(|duration| !duration.is_zero())
    }
}

/// Why the service cannot use its settings.
#[derive(Debug, Error)]
pub(crate) enum ConfigError {
    #[error("{}: {source}", .path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("{}: {source}", .path.display())]
    Parse {
        path:   PathBuf,
        source: toml::de::Error,
    },
    #[error("{}: `{key}` {reason}", .path.display())]
    Value {
        path:   PathBuf,
        key:    &'static str,
        reason: String,
    },
}

/// The checked settings of the service.
#[derive(Debug)]
pub(crate) struct Config {
    roots:             Vec<RootConfig>,
    measure_limits:    MeasureLimits,
    settle:            Duration,
    refresh:           Duration,
    runtime_directory: PathBuf,
}

impl Config {
    pub(crate) fn read(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(path, &text)
    }

    fn parse(path: &Path, text: &str) -> Result<Self, ConfigError> {
        const INTERVAL_FIELD: &str = "interval_seconds";
        const SHARE_FIELD: &str = "processor_share";
        const INTERVAL: &str = "measure.interval_seconds";
        const SHARE: &str = "measure.processor_share";

        let mut file: ConfigFile = toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        let invalid = |key, reason: String| ConfigError::Value {
            path: path.to_path_buf(),
            key,
            reason,
        };
        if file.roots.is_empty() {
            return Err(invalid("roots", "names no root".to_owned()));
        }
        let mut paths = HashSet::new();
        for root in &mut file.roots {
            if !roots::absolute_root(&root.path) {
                return Err(invalid(
                    "roots.path",
                    format!(
                        "must be absolute and contain no '..': {}",
                        root.path.display()
                    ),
                ));
            }
            root.path = root.path.components().collect();
            if !paths.insert(root.path.clone()) {
                return Err(invalid(
                    "roots.path",
                    format!("names a root twice: {}", root.path.display()),
                ));
            }
        }
        if file.runtime_directory.is_relative() {
            return Err(invalid(
                "runtime_directory",
                format!(
                    "holds a path that is not absolute: {}",
                    file.runtime_directory.display()
                ),
            ));
        }
        let seconds = |key, count: Seconds| {
            count
                .positive()
                .ok_or_else(|| invalid(key, "must give a positive duration".to_owned()))
        };
        if let Some(key) = file
            .measure
            .keys()
            .find(|key| ![INTERVAL_FIELD, SHARE_FIELD].contains(&key.as_str()))
        {
            return Err(invalid(
                "measure",
                format!("contains unknown key `measure.{key}`"),
            ));
        }
        let mut setting = |field, key| {
            file.measure
                .remove(field)
                .ok_or_else(|| invalid(key, "is required".to_owned()))
        };
        let interval = setting(INTERVAL_FIELD, INTERVAL)?
            .try_into()
            .map_err(|error: toml::de::Error| invalid(INTERVAL, error.message().to_owned()))?;
        let share = setting(SHARE_FIELD, SHARE)?
            .try_into()
            .map_err(|error: toml::de::Error| invalid(SHARE, error.message().to_owned()))?;
        let interval = seconds(INTERVAL, interval)?;
        let measure_limits = MeasureLimits::new(interval, share)
            .map_err(|error| invalid(SHARE, error.to_string()))?;
        let settle = seconds("settle_seconds", file.settle_seconds)?;
        let refresh = seconds("refresh_seconds", file.refresh_seconds)?;
        if refresh < settle {
            return Err(invalid(
                "refresh_seconds",
                "is shorter than `settle_seconds`".to_owned(),
            ));
        }
        Ok(Self {
            roots: file.roots,
            measure_limits,
            settle,
            refresh,
            runtime_directory: file.runtime_directory,
        })
    }

    pub(crate) fn roots(&self) -> &[RootConfig] { &self.roots }

    pub(crate) const fn measure_limits(&self) -> MeasureLimits { self.measure_limits }

    pub(crate) const fn settle(&self) -> Duration { self.settle }

    pub(crate) const fn refresh(&self) -> Duration { self.refresh }

    pub(crate) fn runtime_directory(&self) -> &Path { &self.runtime_directory }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use super::Config;
    use crate::roots::Depth;
    use crate::roots::FollowMode;

    const PATH: &str = "/etc/cargo-tonnage.toml";
    const LINES: [&str; 8] = [
        "measure.interval_seconds = 10",
        "measure.processor_share = 0.05",
        "settle_seconds = 2",
        "refresh_seconds = 60",
        r#"runtime_directory = "/run/cargo-tonnage""#,
        "[[roots]]\npath = \"/build\"",
        "depth = 2",
        "follow = \"index\"",
    ];

    fn parse(lines: &[&str]) -> Result<Config, String> {
        Config::parse(Path::new(PATH), &lines.join("\n")).map_err(|error| error.to_string())
    }

    #[test]
    fn a_complete_file_gives_each_value() {
        let config = parse(&LINES).expect("read the settings");
        assert_eq!(config.roots().len(), 1);
        let root = config.roots().first().expect("get the configured root");
        assert_eq!(root.path, Path::new("/build"));
        assert_eq!(root.depth, Depth::Grandchildren);
        assert_eq!(root.follow, FollowMode::Index);
        assert_eq!(config.settle(), Duration::from_secs(2));
        assert_eq!(config.refresh(), Duration::from_secs(60));
        assert_eq!(config.runtime_directory(), Path::new("/run/cargo-tonnage"));
    }

    #[test]
    fn each_error_names_its_key() {
        for (index, line, key) in [
            (5, "[[roots]]\npath = \"build\"", "roots.path"),
            (6, "depth = 3", "depth"),
            (7, "follow = \"wrong\"", "follow"),
            (
                0,
                "measure.interval_seconds = 0",
                "measure.interval_seconds",
            ),
            (
                1,
                "measure.processor_share = -0.5",
                "measure.processor_share",
            ),
            (
                1,
                "measure.processor_share = nan",
                "measure.processor_share",
            ),
            (
                1,
                "measure.processor_share = 1.5",
                "measure.processor_share",
            ),
            (
                0,
                r#"measure.interval_seconds = "ten""#,
                "measure.interval_seconds",
            ),
            (
                1,
                r#"measure.processor_share = "half""#,
                "measure.processor_share",
            ),
            (1, "measure.unexpected = 1", "measure.unexpected"),
            (2, "settle_seconds = 0", "settle_seconds"),
            (3, "refresh_seconds = 0", "refresh_seconds"),
            (3, "refresh_seconds = 1", "refresh_seconds"),
            (4, "runtime_directory = \"run\"", "runtime_directory"),
            (7, "follow = \"index\"\ncolour = 1", "colour"),
        ] {
            let mut lines = LINES;
            lines[index] = line;
            let error = parse(&lines).expect_err("refuse the value");
            assert!(error.contains(key), "{key} is not in: {error}");
            assert!(error.starts_with(PATH), "the path is not in: {error}");
        }
        let error = parse(
            &LINES[..5]
                .iter()
                .copied()
                .chain(["roots = []"])
                .collect::<Vec<_>>(),
        )
        .expect_err("refuse empty roots");
        assert!(error.contains("`roots`"), "{error}");
    }

    #[test]
    fn each_missing_key_is_named() {
        for index in [0, 1, 2, 3, 4, 6, 7] {
            let mut lines = LINES.to_vec();
            let removed = lines.remove(index);
            let key = removed
                .split_ascii_whitespace()
                .next()
                .expect("get the key");
            let error = parse(&lines).expect_err("require the key");
            assert!(
                error.contains(&format!("`{key}`")),
                "{key} is not in: {error}"
            );
        }
        for (lines, key) in [
            (&LINES[..5], "roots"),
            (&LINES[2..], "measure"),
            (
                &[&LINES[..5], &["[[roots]]", LINES[6], LINES[7]]].concat()[..],
                "path",
            ),
        ] {
            let error = parse(lines).expect_err("require the key");
            assert!(
                error.contains(&format!("`{key}`")),
                "{key} is not in: {error}"
            );
        }
    }
}
