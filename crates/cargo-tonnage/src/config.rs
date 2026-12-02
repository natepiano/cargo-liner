//! The settings file of the service.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

/// The settings file as it is written. Each key is required.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    drives:            Vec<PathBuf>,
    keep_bytes:        u64,
    settle_seconds:    u64,
    refresh_seconds:   u64,
    runtime_directory: PathBuf,
}

/// A key of the settings file that has a value the service cannot use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    Drives,
    SettleSeconds,
    RefreshSeconds,
    RuntimeDirectory,
}

impl Display for Key {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Drives => "drives",
            Self::SettleSeconds => "settle_seconds",
            Self::RefreshSeconds => "refresh_seconds",
            Self::RuntimeDirectory => "runtime_directory",
        })
    }
}

/// What is wrong with the value of a [`Key`].
#[derive(Debug, Error)]
pub(crate) enum Problem {
    #[error("names no drive")]
    Empty,
    #[error("holds a path that is not absolute: {}", .0.display())]
    NotAbsolute(PathBuf),
    #[error("is zero")]
    Zero,
    #[error("is shorter than `settle_seconds`")]
    ShorterThanSettle,
}

/// Why the service has no [`Config`].
#[derive(Debug, Error)]
pub(crate) enum ConfigError {
    #[error("{}: {source}", .path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("{}: {source}", .path.display())]
    Parse {
        path:   PathBuf,
        source: toml::de::Error,
    },
    #[error("{}: `{key}` {problem}", .path.display())]
    Value {
        path:    PathBuf,
        key:     Key,
        problem: Problem,
    },
}

/// The checked settings of the service.
#[derive(Debug)]
pub(crate) struct Config {
    drives:            Vec<PathBuf>,
    keep_bytes:        u64,
    settle:            Duration,
    refresh:           Duration,
    runtime_directory: PathBuf,
}

impl Config {
    /// Read and check the settings file at `path`.
    pub(crate) fn read(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(path, &text)
    }

    /// Check the settings text `text` of the file at `path`.
    fn parse(path: &Path, text: &str) -> Result<Self, ConfigError> {
        let file: ConfigFile = toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        let problem = |key, problem| ConfigError::Value {
            path: path.to_path_buf(),
            key,
            problem,
        };
        if file.drives.is_empty() {
            return Err(problem(Key::Drives, Problem::Empty));
        }
        if let Some(drive) = file.drives.iter().find(|drive| drive.is_relative()) {
            return Err(problem(Key::Drives, not_absolute(drive)));
        }
        if file.runtime_directory.is_relative() {
            return Err(problem(
                Key::RuntimeDirectory,
                not_absolute(&file.runtime_directory),
            ));
        }
        let settle =
            seconds(file.settle_seconds).map_err(|error| problem(Key::SettleSeconds, error))?;
        let refresh =
            seconds(file.refresh_seconds).map_err(|error| problem(Key::RefreshSeconds, error))?;
        if refresh < settle {
            return Err(problem(Key::RefreshSeconds, Problem::ShorterThanSettle));
        }
        Ok(Self {
            drives: file.drives,
            keep_bytes: file.keep_bytes,
            settle,
            refresh,
            runtime_directory: file.runtime_directory,
        })
    }

    /// The mount of each drive to measure. The list is never empty.
    pub(crate) fn drives(&self) -> &[PathBuf] { &self.drives }

    /// The size from which a folder is in the sizes file.
    pub(crate) const fn keep_bytes(&self) -> u64 { self.keep_bytes }

    /// The shortest time between two writes of the sizes file.
    pub(crate) const fn settle(&self) -> Duration { self.settle }

    /// The longest time between two writes of the sizes file.
    pub(crate) const fn refresh(&self) -> Duration { self.refresh }

    /// The folder of the sizes file and the control socket.
    pub(crate) fn runtime_directory(&self) -> &Path { &self.runtime_directory }
}

fn not_absolute(path: &Path) -> Problem { Problem::NotAbsolute(path.to_path_buf()) }

/// Convert a positive number of seconds to a duration.
const fn seconds(count: u64) -> Result<Duration, Problem> {
    if count == 0 {
        return Err(Problem::Zero);
    }
    Ok(Duration::from_secs(count))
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

    const PATH: &str = "/etc/cargo-tonnage.toml";

    const LINES: [&str; 5] = [
        r#"drives = ["/", "/build"]"#,
        "keep_bytes = 268435456",
        "settle_seconds = 2",
        "refresh_seconds = 60",
        r#"runtime_directory = "/run/cargo-tonnage""#,
    ];

    fn parse(lines: &[&str]) -> Result<Config, String> {
        Config::parse(Path::new(PATH), &lines.join("\n")).map_err(|error| error.to_string())
    }

    /// The settings file with the line that starts with `key` in place of `line`.
    fn with(key: &str, line: &str) -> Vec<String> {
        LINES
            .iter()
            .map(|&current| {
                if current.starts_with(key) {
                    line.to_owned()
                } else {
                    current.to_owned()
                }
            })
            .collect()
    }

    fn error_of(lines: &[String]) -> String {
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        parse(&lines).expect_err("the settings are refused")
    }

    #[test]
    fn a_complete_file_gives_each_value() {
        let config = parse(&LINES).expect("the settings are read");
        assert_eq!(config.drives(), [Path::new("/"), Path::new("/build")]);
        assert_eq!(config.keep_bytes(), 268_435_456);
        assert_eq!(config.settle(), Duration::from_secs(2));
        assert_eq!(config.refresh(), Duration::from_secs(60));
        assert_eq!(config.runtime_directory(), Path::new("/run/cargo-tonnage"));
    }

    #[test]
    fn each_error_names_its_key() {
        let cases = [
            (with("drives", "drives = []"), "`drives`"),
            (with("drives", r#"drives = ["build"]"#), "`drives`"),
            (
                with("settle_seconds", "settle_seconds = 0"),
                "`settle_seconds`",
            ),
            (
                with("refresh_seconds", "refresh_seconds = 0"),
                "`refresh_seconds`",
            ),
            (
                with("refresh_seconds", "refresh_seconds = 1"),
                "`refresh_seconds`",
            ),
            (
                with("runtime_directory", r#"runtime_directory = "run""#),
                "`runtime_directory`",
            ),
            (with("keep_bytes", "keep_bytes = 1\ncolour = 1"), "`colour`"),
        ];
        for (lines, key) in cases {
            let error = error_of(&lines);
            assert!(error.contains(key), "{key} is not in: {error}");
            assert!(error.starts_with(PATH), "the path is not in: {error}");
        }
    }

    #[test]
    fn each_missing_key_is_named() {
        for (index, line) in LINES.iter().enumerate() {
            let key = line.split(' ').next().expect("a key");
            let mut lines: Vec<String> = LINES.iter().map(|&line| line.to_owned()).collect();
            lines.remove(index);
            let error = error_of(&lines);
            assert!(
                error.contains(&format!("`{key}`")),
                "{key} is not in: {error}"
            );
        }
    }
}
