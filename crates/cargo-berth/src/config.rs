//! Repository-local configuration for `cargo-berth`.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use crate::answer::OverlapApprover;
use crate::ledger::IntegrationTarget;

const APPROVER_KEY: &str = "approver";
const CLAUDE_DIRECTORY: &str = ".claude";
const CONFIGURATION_DIRECTORY: &str = "config";
const CONFIGURATION_FILE: &str = "berth.toml";
const DEFAULT_ANSWER_KEY: &str = "default_answer";
const DEFAULT_MAXIMUM_ORDERING_EDGES: u32 = 512;
const DEFAULT_MAXIMUM_RESERVATIONS: u32 = 128;
const DEFAULT_TRUNK: &str = "main";
const GATE_MODE_KEY: &str = "gate_mode";
const GIT_EXCLUDE_FILE: &str = "exclude";
const GIT_INFO_DIRECTORY: &str = "info";
const MAXIMUM_ORDERING_EDGES_KEY: &str = "maximum_ordering_edges";
const MAXIMUM_RESERVATIONS_KEY: &str = "maximum_reservations";
const TRUNK_KEY: &str = "trunk";

/// A resource available only to a repository enrolled in berth coordination.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Enrollment<T> {
    /// The repository is configured and participating.
    Enrolled(T),
    /// The repository has no configuration file, so it is not participating.
    Unconfigured {
        /// Where `cargo-berth init` would write the configuration.
        expected_configuration_path: PathBuf,
    },
}

/// The files one worktree consults for its configuration.
///
/// The configuration file is per-worktree and ignored through the common Git
/// `info/exclude` unless already tracked. A linked worktree reads
/// its own limits and gate mode first, but only the main worktree's `trunk`,
/// `approver`, and `default_answer` keys define the repository trunk and overlap policy
/// when the main configuration exists.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConfigurationLookup<'a> {
    /// Only the worktree's own file counts: a main worktree, or a linked worktree of a
    /// bare repository, which has no main worktree to read from.
    Own {
        /// The worktree whose file is read.
        repository_root: &'a Path,
    },
    /// The worktree's own file first, then the main worktree's.
    OwnThenMain {
        /// The linked worktree whose file is read first.
        repository_root:      &'a Path,
        /// The main worktree whose file answers when the linked worktree has none.
        main_repository_root: &'a Path,
    },
}

/// Per-repository policy read by future reservation and gate verbs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BerthConfig {
    /// The local branch considered trunk.
    pub(crate) trunk:                  String,
    /// The file that supplies the trunk when the command reads the policy.
    trunk_path:                        Option<PathBuf>,
    /// The maximum number of live reservations the graph may contain.
    pub(crate) maximum_reservations:   u32,
    /// The maximum number of declared ordering edges the graph may contain.
    pub(crate) maximum_ordering_edges: u32,
    /// Whether the trunk gate reports or rejects an invalid integration.
    pub(crate) gate_mode:              GateMode,
    /// The worktree whose session chooses overlap answers, when the repository names one.
    approver:                          Option<ApproverWorktree>,
    /// The answer an unanswered overlap records instead of stopping, when the repository names
    /// one.
    pub(crate) default_answer:         Option<DefaultAnswer>,
}

/// The absolute worktree path whose session chooses overlap answers.
///
/// Overlap refusals route their answer choice here. The engine does not check who records an
/// answer.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ApproverWorktree(PathBuf);

/// The overlap answer a repository records for a claim or first-touch edit that names none.
///
/// An explicit answer on the claim still wins; this applies only where the overlap would
/// otherwise stop the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DefaultAnswer {
    /// Authorize the edit against every current holder of the overlapping paths and record no
    /// integration order, so whichever checkpoint is ready first merges first.
    FirstReady,
}

/// Whether a configuration file exists and contains validated repository policy.
#[derive(Clone, Debug, Eq, PartialEq)]
enum ConfigurationFilePresence {
    /// No configuration file exists at the requested path.
    Missing,
    /// The file exists and its policy is valid.
    Present(BerthConfig),
}

/// The repository's selected trunk-gate policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GateMode {
    /// Evaluate the gate and report its decision without rejecting the update.
    Observe,
    /// Reject updates that violate the gate's ordering decision.
    Enforce,
}

/// Whether initialization created a resource or retained an existing one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InitializationState {
    /// The initialization call created the resource.
    Created,
    /// The initialization call left the existing resource unchanged.
    Existing,
}

impl Default for BerthConfig {
    fn default() -> Self {
        Self {
            trunk_path:             None,
            trunk:                  DEFAULT_TRUNK.to_owned(),
            maximum_reservations:   DEFAULT_MAXIMUM_RESERVATIONS,
            maximum_ordering_edges: DEFAULT_MAXIMUM_ORDERING_EDGES,
            gate_mode:              GateMode::Observe,
            approver:               None,
            default_answer:         None,
        }
    }
}

impl BerthConfig {
    /// Return the configuration location relative to a worktree root.
    pub(crate) fn relative_path() -> PathBuf {
        Path::new(CLAUDE_DIRECTORY)
            .join(CONFIGURATION_DIRECTORY)
            .join(CONFIGURATION_FILE)
    }

    /// Return this repository's configuration location.
    fn path(repository_root: &Path) -> PathBuf { repository_root.join(Self::relative_path()) }

    /// Ignore the configuration in every worktree, retaining existing exclude entries.
    pub(crate) fn exclude_from_git(common_git_directory: &Path) -> Result<(), ConfigError> {
        let info_directory = common_git_directory.join(GIT_INFO_DIRECTORY);
        let exclude_path = info_directory.join(GIT_EXCLUDE_FILE);
        let contents = match fs::read(&exclude_path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(ConfigError::io("read", &exclude_path, error)),
        };
        let configuration_path = Self::relative_path().to_string_lossy().replace('\\', "/");
        if contents.split(|byte| *byte == b'\n').any(|line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            line.strip_prefix(b"/").unwrap_or(line) == configuration_path.as_bytes()
        }) {
            return Ok(());
        }

        fs::create_dir_all(&info_directory)
            .map_err(|error| ConfigError::io("create", &info_directory, error))?;
        let mut exclude_file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&exclude_path)
            .map_err(|error| ConfigError::io("open for append", &exclude_path, error))?;
        let separator = if contents.is_empty() || contents.ends_with(b"\n") {
            ""
        } else {
            "\n"
        };
        writeln!(exclude_file, "{separator}/{configuration_path}")
            .map_err(|error| ConfigError::io("append to", &exclude_path, error))?;
        exclude_file
            .sync_all()
            .map_err(|error| ConfigError::io("sync", &exclude_path, error))?;
        Ok(())
    }

    /// Initialize the main worktree's configuration, carrying over linked policy when absent.
    pub(crate) fn initialize(
        lookup: &ConfigurationLookup<'_>,
    ) -> Result<InitializationState, ConfigError> {
        let repository_root = match *lookup {
            ConfigurationLookup::Own { repository_root } => repository_root,
            ConfigurationLookup::OwnThenMain {
                main_repository_root,
                ..
            } => main_repository_root,
        };
        let configuration_path = Self::path(repository_root);
        if let ConfigurationFilePresence::Present(_) = Self::read_file(&configuration_path)? {
            return Ok(InitializationState::Existing);
        }
        let configuration = match *lookup {
            ConfigurationLookup::Own { .. } => Self::default(),
            ConfigurationLookup::OwnThenMain {
                repository_root, ..
            } => match Self::read_file(&Self::path(repository_root))? {
                ConfigurationFilePresence::Missing => Self::default(),
                ConfigurationFilePresence::Present(configuration) => configuration,
            },
        };
        let configuration_parent = configuration_path
            .parent()
            .ok_or_else(|| ConfigError::InvalidPath(configuration_path.clone()))?;
        fs::create_dir_all(configuration_parent)
            .map_err(|error| ConfigError::io("create", configuration_parent, error))?;

        let mut configuration_file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&configuration_path)
        {
            Ok(configuration_file) => configuration_file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let contents = fs::read_to_string(&configuration_path)
                    .map_err(|error| ConfigError::io("read", &configuration_path, error))?;
                Self::parse_file(&configuration_path, &contents)?;
                return Ok(InitializationState::Existing);
            },
            Err(error) => return Err(ConfigError::io("create", &configuration_path, error)),
        };
        configuration_file
            .write_all(configuration.to_toml().as_bytes())
            .map_err(|error| ConfigError::io("write", &configuration_path, error))?;
        configuration_file
            .sync_all()
            .map_err(|error| ConfigError::io("sync", &configuration_path, error))?;
        Ok(InitializationState::Created)
    }

    /// Read and validate this worktree's configuration.
    ///
    /// A linked worktree's own file supplies its limits, but whenever the main worktree's
    /// file exists it alone supplies `trunk`, `gate_mode`, `approver`, and `default_answer`:
    /// the gate hook is installed once for the repository, so every worktree must judge against
    /// the same trunk under the same policy the hook enforces, and answer overlaps the same way.
    ///
    /// When no file answers, the reported path is the one `cargo-berth init` should
    /// create: a linked worktree names the main worktree's file, because a file written
    /// there serves every worktree while one written in the linked worktree serves only
    /// itself.
    pub(crate) fn read(lookup: &ConfigurationLookup<'_>) -> Result<Enrollment<Self>, ConfigError> {
        let repository_root = match *lookup {
            ConfigurationLookup::Own { repository_root }
            | ConfigurationLookup::OwnThenMain {
                repository_root, ..
            } => repository_root,
        };
        let own_path = Self::path(repository_root);
        if let ConfigurationFilePresence::Present(mut configuration) = Self::read_file(&own_path)? {
            if let ConfigurationLookup::OwnThenMain {
                main_repository_root,
                ..
            } = *lookup
                && let ConfigurationFilePresence::Present(main) =
                    Self::read_file(&Self::path(main_repository_root))?
            {
                configuration.trunk = main.trunk;
                configuration.gate_mode = main.gate_mode;
                configuration.approver = main.approver;
                configuration.default_answer = main.default_answer;
                configuration.trunk_path = Some(Self::path(main_repository_root));
                return Ok(Enrollment::Enrolled(configuration));
            }
            configuration.trunk_path = Some(own_path);
            return Ok(Enrollment::Enrolled(configuration));
        }
        match *lookup {
            ConfigurationLookup::Own { .. } => Ok(Enrollment::Unconfigured {
                expected_configuration_path: own_path,
            }),
            ConfigurationLookup::OwnThenMain {
                main_repository_root,
                ..
            } => Self::read(&ConfigurationLookup::Own {
                repository_root: main_repository_root,
            }),
        }
    }

    /// The local branch selected as repository trunk.
    pub(crate) fn repository_trunk(&self) -> Result<IntegrationTarget, String> {
        IntegrationTarget::from_branch_argument(&self.trunk).map_err(|reason| {
            self.trunk_path.as_ref().map_or_else(
                || reason.to_string(),
                |path| {
                    format!(
                        "Cannot parse the configured trunk branch at {}: {reason}",
                        path.display()
                    )
                },
            )
        })
    }

    /// Name the configured approver relative to a caller working in `caller_worktree_root`.
    pub(crate) fn overlap_approver(&self, caller_worktree_root: &Path) -> Option<OverlapApprover> {
        self.approver
            .as_ref()
            .map(|approver| OverlapApprover::for_caller(&approver.0, caller_worktree_root))
    }

    /// Read and validate one configuration file, or report that it does not exist.
    fn read_file(configuration_path: &Path) -> Result<ConfigurationFilePresence, ConfigError> {
        match fs::read_to_string(configuration_path) {
            Ok(contents) => Self::parse_file(configuration_path, &contents)
                .map(ConfigurationFilePresence::Present),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                Ok(ConfigurationFilePresence::Missing)
            },
            Err(error) => Err(ConfigError::io("read", configuration_path, error)),
        }
    }

    fn to_toml(&self) -> String {
        let gate_mode = match self.gate_mode {
            GateMode::Observe => "observe",
            GateMode::Enforce => "enforce",
        };
        let approver = self.approver.as_ref().map_or_else(String::new, |approver| {
            format!("{APPROVER_KEY} = \"{}\"\n", approver.0.display())
        });
        let default_answer = self
            .default_answer
            .map_or_else(String::new, |default_answer| {
                let value = match default_answer {
                    DefaultAnswer::FirstReady => "first_ready",
                };
                format!("{DEFAULT_ANSWER_KEY} = \"{value}\"\n")
            });
        format!(
            "{TRUNK_KEY} = \"{}\"\n{MAXIMUM_RESERVATIONS_KEY} = {}\n{MAXIMUM_ORDERING_EDGES_KEY} = {}\n{GATE_MODE_KEY} = \"{gate_mode}\"\n{approver}{default_answer}",
            self.trunk, self.maximum_reservations, self.maximum_ordering_edges
        )
    }

    fn parse_file(path: &Path, contents: &str) -> Result<Self, ConfigError> {
        Self::from_toml(contents)
            .map_err(|error| ConfigError::FileSyntax(path.to_owned(), Box::new(error)))
    }

    fn from_toml(contents: &str) -> Result<Self, ConfigError> {
        let mut parsed_config_values = ParsedConfigValues::default();
        for line in contents.lines() {
            let stripped_line = strip_comment(line)?.trim();
            if stripped_line.is_empty() {
                continue;
            }
            let (key, value) = stripped_line
                .split_once('=')
                .ok_or_else(|| ConfigError::InvalidSyntax(stripped_line.to_owned()))?;
            parsed_config_values.set(key.trim(), value.trim())?;
        }
        Ok(parsed_config_values.finish())
    }
}

#[derive(Default)]
struct ParsedConfigValues {
    trunk:                  ConfigValue<String>,
    maximum_reservations:   ConfigValue<u32>,
    maximum_ordering_edges: ConfigValue<u32>,
    gate_mode:              ConfigValue<GateMode>,
    approver:               ConfigValue<Option<ApproverWorktree>>,
    default_answer:         ConfigValue<Option<DefaultAnswer>>,
}

impl ParsedConfigValues {
    fn set(&mut self, key: &str, value: &str) -> Result<(), ConfigError> {
        match key {
            TRUNK_KEY => self.trunk.set(key, parse_toml_string(value)?),
            MAXIMUM_RESERVATIONS_KEY => self
                .maximum_reservations
                .set(key, parse_unsigned_integer(key, value)?),
            MAXIMUM_ORDERING_EDGES_KEY => self
                .maximum_ordering_edges
                .set(key, parse_unsigned_integer(key, value)?),
            GATE_MODE_KEY => self.gate_mode.set(key, GateMode::parse(value)?),
            APPROVER_KEY => self
                .approver
                .set(key, Some(ApproverWorktree::parse(value)?)),
            DEFAULT_ANSWER_KEY => self
                .default_answer
                .set(key, Some(DefaultAnswer::parse(value)?)),
            _ => Err(ConfigError::UnknownKey(key.to_owned())),
        }
    }

    fn finish(self) -> BerthConfig {
        let BerthConfig {
            trunk,
            trunk_path,
            maximum_reservations,
            maximum_ordering_edges,
            gate_mode,
            approver,
            default_answer,
        } = BerthConfig::default();
        BerthConfig {
            trunk_path,
            trunk: self.trunk.into_or(trunk),
            maximum_reservations: self.maximum_reservations.into_or(maximum_reservations),
            maximum_ordering_edges: self.maximum_ordering_edges.into_or(maximum_ordering_edges),
            gate_mode: self.gate_mode.into_or(gate_mode),
            approver: self.approver.into_or(approver),
            default_answer: self.default_answer.into_or(default_answer),
        }
    }
}

#[derive(Default)]
enum ConfigValue<Value> {
    #[default]
    Missing,
    Present(Value),
}

impl<Value> ConfigValue<Value> {
    fn set(&mut self, key: &str, value: Value) -> Result<(), ConfigError> {
        match self {
            Self::Missing => {
                *self = Self::Present(value);
                Ok(())
            },
            Self::Present(_) => Err(ConfigError::DuplicateKey(key.to_owned())),
        }
    }

    fn into_or(self, default: Value) -> Value {
        match self {
            Self::Missing => default,
            Self::Present(value) => value,
        }
    }
}

impl GateMode {
    /// Return whether invalid trunk updates must be rejected.
    pub(crate) const fn enforces(self) -> bool { matches!(self, Self::Enforce) }

    fn parse(value: &str) -> Result<Self, ConfigError> {
        match parse_toml_string(value)?.as_str() {
            "observe" => Ok(Self::Observe),
            "enforce" => Ok(Self::Enforce),
            _ => Err(ConfigError::InvalidValue {
                key:   GATE_MODE_KEY.to_owned(),
                value: value.to_owned(),
            }),
        }
    }
}

impl DefaultAnswer {
    fn parse(value: &str) -> Result<Self, ConfigError> {
        match parse_toml_string(value)?.as_str() {
            "first_ready" => Ok(Self::FirstReady),
            _ => Err(ConfigError::InvalidValue {
                key:   DEFAULT_ANSWER_KEY.to_owned(),
                value: value.to_owned(),
            }),
        }
    }
}

impl ApproverWorktree {
    /// Accept only a non-empty absolute path, so every worktree resolves the same approver.
    fn parse(value: &str) -> Result<Self, ConfigError> {
        let path = PathBuf::from(parse_toml_string(value)?);
        if path.is_absolute() {
            Ok(Self(path))
        } else {
            Err(ConfigError::InvalidValue {
                key:   APPROVER_KEY.to_owned(),
                value: value.to_owned(),
            })
        }
    }
}

fn parse_toml_string(value: &str) -> Result<String, ConfigError> {
    let Some(without_opening_quote) = value.strip_prefix('"') else {
        return Err(ConfigError::InvalidSyntax(value.to_owned()));
    };
    let Some(string_contents) = without_opening_quote.strip_suffix('"') else {
        return Err(ConfigError::UnterminatedString(value.to_owned()));
    };
    if string_contents.contains('"') {
        return Err(ConfigError::InvalidSyntax(value.to_owned()));
    }
    Ok(string_contents.to_owned())
}

fn strip_comment(line: &str) -> Result<&str, ConfigError> {
    let mut quoted_string = false;
    for (index, character) in line.char_indices() {
        match character {
            '"' => quoted_string = !quoted_string,
            '#' if !quoted_string => return Ok(&line[..index]),
            _ => {},
        }
    }
    if quoted_string {
        return Err(ConfigError::UnterminatedString(line.to_owned()));
    }
    Ok(line)
}

fn parse_unsigned_integer(key: &str, value: &str) -> Result<u32, ConfigError> {
    value.parse().map_err(|_| ConfigError::InvalidValue {
        key:   key.to_owned(),
        value: value.to_owned(),
    })
}

/// A failure while reading or creating repository policy.
#[derive(Debug)]
pub(crate) enum ConfigError {
    /// The configuration path had no parent directory.
    InvalidPath(PathBuf),
    /// Filesystem access failed.
    Io {
        /// The operation that failed.
        operation: &'static str,
        /// The path the operation used.
        path:      PathBuf,
        /// The filesystem error.
        error:     std::io::Error,
    },
    /// The file contains invalid configuration.
    FileSyntax(PathBuf, Box<Self>),
    /// A line was not in the supported key/value form.
    InvalidSyntax(String),
    /// The trunk diagnostic includes the source file when available.
    InvalidTrunk(String),
    /// A known key contained an invalid value.
    InvalidValue {
        /// The invalid key.
        key:   String,
        /// The malformed value.
        value: String,
    },
    /// A quoted configuration value had no closing quote.
    UnterminatedString(String),
    /// A field appeared more than once.
    DuplicateKey(String),
    /// A field is not part of this configuration format.
    UnknownKey(String),
}

impl Display for ConfigError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(path) => {
                write!(
                    formatter,
                    "configuration path has no parent: {}",
                    path.display()
                )
            },
            Self::Io {
                operation,
                path,
                error,
            } => {
                write!(formatter, "Cannot {operation} {}: {error}", path.display())
            },
            Self::FileSyntax(path, error) => write!(formatter, "{}: {error}", path.display()),
            Self::InvalidSyntax(line) => {
                write!(formatter, "invalid berth configuration syntax: {line}")
            },
            Self::InvalidTrunk(reason) => formatter.write_str(reason),
            Self::InvalidValue { key, value } => {
                write!(formatter, "invalid value for {key}: {value}")
            },
            Self::UnterminatedString(value) => {
                write!(
                    formatter,
                    "unterminated berth configuration string: {value}"
                )
            },
            Self::DuplicateKey(key) => {
                write!(formatter, "duplicate berth configuration key: {key}")
            },
            Self::UnknownKey(key) => write!(formatter, "unknown berth configuration key: {key}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl ConfigError {
    fn io(operation: &'static str, path: &Path, error: std::io::Error) -> Self {
        Self::Io {
            operation,
            path: path.to_path_buf(),
            error,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Error;
    use std::io::ErrorKind;
    use std::path::Path;
    use std::path::PathBuf;

    use tempfile::tempdir;

    use super::ApproverWorktree;
    use super::BerthConfig;
    use super::ConfigError;
    use super::ConfigurationFilePresence;
    use super::ConfigurationLookup;
    use super::DefaultAnswer;
    use super::Enrollment;
    use super::GateMode;
    use super::InitializationState;
    use crate::gate::GateError;
    use crate::ledger::LedgerError;
    use crate::output::CommandVerb;
    use crate::output::OutputEnvelope;
    use crate::reconcile::ReconcileError;

    #[test]
    fn default_configuration_round_trips() {
        let berth_config = BerthConfig::default();

        assert!(
            BerthConfig::from_toml(&berth_config.to_toml())
                .is_ok_and(|parsed_configuration| parsed_configuration == berth_config)
        );
        assert_eq!(BerthConfig::default().gate_mode, GateMode::Observe);
    }

    #[test]
    fn empty_configuration_uses_every_default() {
        assert!(
            BerthConfig::from_toml("")
                .is_ok_and(|configuration| configuration == BerthConfig::default())
        );
    }

    #[test]
    fn partial_configuration_uses_defaults_for_omitted_values() {
        let expected_berth_config = BerthConfig {
            trunk: "release".to_owned(),
            ..BerthConfig::default()
        };

        assert!(
            BerthConfig::from_toml("trunk = \"release\"")
                .is_ok_and(|configuration| configuration == expected_berth_config)
        );
    }

    #[test]
    fn an_absolute_approver_round_trips() {
        let berth_config = BerthConfig {
            approver: Some(ApproverWorktree(PathBuf::from("/work/hana_catalyst"))),
            ..BerthConfig::default()
        };

        assert!(
            BerthConfig::from_toml("approver = \"/work/hana_catalyst\"")
                .is_ok_and(|parsed_configuration| parsed_configuration == berth_config)
        );
        assert!(
            BerthConfig::from_toml(&berth_config.to_toml())
                .is_ok_and(|parsed_configuration| parsed_configuration == berth_config)
        );
    }

    #[test]
    fn a_default_answer_round_trips_and_rejects_unknown_answers() {
        let berth_config = BerthConfig {
            default_answer: Some(DefaultAnswer::FirstReady),
            ..BerthConfig::default()
        };

        assert!(
            BerthConfig::from_toml("default_answer = \"first_ready\"")
                .is_ok_and(|parsed_configuration| parsed_configuration == berth_config)
        );
        assert!(
            BerthConfig::from_toml(&berth_config.to_toml())
                .is_ok_and(|parsed_configuration| parsed_configuration == berth_config)
        );
        assert!(!BerthConfig::default().to_toml().contains("default_answer"));
        for unknown_answer in ["holder_first", "requester_first"] {
            assert!(matches!(
                BerthConfig::from_toml(&format!("default_answer = \"{unknown_answer}\"")),
                Err(ConfigError::InvalidValue { ref key, .. }) if key == "default_answer"
            ));
        }
    }

    #[test]
    fn an_empty_or_relative_approver_is_an_invalid_value() {
        for approver in ["\"\"", "\"work/hana_catalyst\"", "\"./hana_catalyst\""] {
            assert!(
                matches!(
                    BerthConfig::from_toml(&format!("approver = {approver}")),
                    Err(ConfigError::InvalidValue { ref key, ref value })
                        if key == "approver" && value == approver
                ),
                "approver = {approver} should be rejected"
            );
        }
        assert!(matches!(
            BerthConfig::from_toml("approver = /work/hana_catalyst"),
            Err(ConfigError::InvalidSyntax(_))
        ));
    }

    #[test]
    fn quoted_values_preserve_hash_characters() {
        assert!(
            BerthConfig::from_toml("trunk = \"release#1\"")
                .is_ok_and(|configuration| configuration.trunk == "release#1")
        );
    }

    #[test]
    fn unconfigured_enrollment_carries_the_expected_path() -> Result<(), Box<dyn std::error::Error>>
    {
        let repository = tempdir()?;
        let expected_path = BerthConfig::path(repository.path());

        match BerthConfig::read(&ConfigurationLookup::Own {
            repository_root: repository.path(),
        }) {
            Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            }) => assert_eq!(expected_configuration_path, expected_path),
            result => {
                return Err(
                    format!("expected unconfigured enrollment, received {result:?}").into(),
                );
            },
        }

        Ok(())
    }

    fn write_configuration(repository_root: &Path, trunk: &str) -> Result<(), ConfigError> {
        let configuration_path = BerthConfig::path(repository_root);
        let parent = configuration_path
            .parent()
            .ok_or_else(|| ConfigError::InvalidPath(configuration_path.clone()))?;
        fs::create_dir_all(parent).map_err(|error| ConfigError::io("create", parent, error))?;
        fs::write(&configuration_path, format!("trunk = \"{trunk}\"\n"))
            .map_err(|error| ConfigError::io("write", &configuration_path, error))?;
        Ok(())
    }

    #[test]
    fn linked_policy_keeps_its_limits_but_reads_main_trunk_and_gate_mode()
    -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;
        write_configuration(main.path(), "main")?;
        let main_path = BerthConfig::path(main.path());
        fs::write(&main_path, "trunk = \"main\"\ngate_mode = \"enforce\"\n")?;
        let path = BerthConfig::path(linked.path());
        fs::create_dir_all(path.parent().ok_or("configuration parent missing")?)?;
        fs::write(
            path,
            "trunk = \"other\"\nmaximum_reservations = 17\ngate_mode = \"observe\"\n",
        )?;
        let Enrollment::Enrolled(configuration) =
            BerthConfig::read(&ConfigurationLookup::OwnThenMain {
                repository_root:      linked.path(),
                main_repository_root: main.path(),
            })?
        else {
            return Err("linked policy was unconfigured".into());
        };
        assert_eq!(configuration.trunk, "main");
        assert_eq!(configuration.gate_mode, GateMode::Enforce);
        assert_eq!(configuration.maximum_reservations, 17);
        Ok(())
    }

    #[test]
    fn only_the_main_worktree_names_the_approver() -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;
        write_configuration(main.path(), "main")?;
        fs::write(
            BerthConfig::path(main.path()),
            "approver = \"/work/main-approver\"\n",
        )?;
        write_configuration(linked.path(), "main")?;
        fs::write(
            BerthConfig::path(linked.path()),
            "approver = \"/work/linked-approver\"\n",
        )?;
        let Enrollment::Enrolled(configuration) =
            BerthConfig::read(&ConfigurationLookup::OwnThenMain {
                repository_root:      linked.path(),
                main_repository_root: main.path(),
            })?
        else {
            return Err("linked policy was unconfigured".into());
        };
        assert_eq!(
            configuration.approver,
            Some(ApproverWorktree(PathBuf::from("/work/main-approver")))
        );
        let approver = configuration
            .overlap_approver(Path::new("/work/main-approver"))
            .ok_or("the approver should be named")?;
        assert!(approver.caller_is_approver);
        assert!(
            !configuration
                .overlap_approver(Path::new("/work/requester"))
                .is_some_and(|approver| approver.caller_is_approver)
        );
        Ok(())
    }

    #[test]
    fn configuration_file_presence_distinguishes_missing_and_valid_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = tempdir()?;
        let path = BerthConfig::path(repository.path());
        assert_eq!(
            BerthConfig::read_file(&path)?,
            ConfigurationFilePresence::Missing
        );

        write_configuration(repository.path(), "release")?;
        assert_eq!(
            BerthConfig::read_file(&path)?,
            ConfigurationFilePresence::Present(BerthConfig {
                trunk: "release".to_owned(),
                ..BerthConfig::default()
            })
        );
        Ok(())
    }

    #[test]
    fn configuration_file_presence_rejects_invalid_files_and_io_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = tempdir()?;
        let path = BerthConfig::path(repository.path());
        write_configuration(repository.path(), "release")?;
        fs::write(&path, "unknown = 1\n")?;
        assert!(matches!(
            BerthConfig::read_file(&path),
            Err(ConfigError::FileSyntax(ref file, ref error)) if file == &path && matches!(**error, ConfigError::UnknownKey(_))
        ));
        for (contents, reason) in [
            ("broken", "invalid berth configuration syntax: broken"),
            (
                "gate_mode = \"bad\"",
                "invalid value for gate_mode: \"bad\"",
            ),
            (
                "trunk = \"bad",
                "unterminated berth configuration string: trunk = \"bad",
            ),
            (
                "trunk = \"one\"\ntrunk = \"two\"",
                "duplicate berth configuration key: trunk",
            ),
            ("unknown = 1", "unknown berth configuration key: unknown"),
        ] {
            fs::write(&path, contents)?;
            assert_eq!(
                BerthConfig::read_file(&path)
                    .err()
                    .ok_or("expected an invalid config")?
                    .to_string(),
                format!("{}: {reason}", path.display())
            );
        }
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        let Err(error @ ConfigError::Io { .. }) = BerthConfig::read_file(&path) else {
            return Err("expected a configuration read error".into());
        };
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot read {}: {}",
                path.display(),
                Error::from_raw_os_error(libc::EISDIR)
            )
        );
        Ok(())
    }

    #[test]
    fn initialization_carries_linked_policy_and_preserves_the_linked_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;
        let berth_config = BerthConfig {
            trunk_path:             None,
            trunk:                  "release".to_owned(),
            maximum_reservations:   17,
            maximum_ordering_edges: 29,
            gate_mode:              GateMode::Enforce,
            approver:               Some(ApproverWorktree(PathBuf::from("/work/approver"))),
            default_answer:         Some(DefaultAnswer::FirstReady),
        };
        write_configuration(linked.path(), &berth_config.trunk)?;
        let linked_contents = format!("# Linked policy\n{}", berth_config.to_toml());
        fs::write(BerthConfig::path(linked.path()), &linked_contents)?;

        assert_eq!(
            BerthConfig::initialize(&ConfigurationLookup::OwnThenMain {
                repository_root:      linked.path(),
                main_repository_root: main.path(),
            })?,
            InitializationState::Created
        );
        assert_eq!(
            BerthConfig::read_file(&BerthConfig::path(main.path()))?,
            ConfigurationFilePresence::Present(berth_config)
        );
        assert_eq!(
            fs::read_to_string(BerthConfig::path(linked.path()))?,
            linked_contents
        );
        Ok(())
    }

    #[test]
    fn initialization_without_linked_policy_creates_main_defaults()
    -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;
        assert_eq!(
            BerthConfig::initialize(&ConfigurationLookup::OwnThenMain {
                repository_root:      linked.path(),
                main_repository_root: main.path(),
            })?,
            InitializationState::Created
        );
        assert_eq!(
            BerthConfig::read_file(&BerthConfig::path(main.path()))?,
            ConfigurationFilePresence::Present(BerthConfig::default())
        );
        assert_eq!(
            BerthConfig::read_file(&BerthConfig::path(linked.path()))?,
            ConfigurationFilePresence::Missing
        );
        Ok(())
    }

    #[test]
    fn invalid_linked_policy_leaves_the_main_configuration_missing()
    -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;
        write_configuration(linked.path(), "release")?;
        fs::write(
            BerthConfig::path(linked.path()),
            "gate_mode = \"invalid\"\n",
        )?;

        assert!(matches!(
            BerthConfig::initialize(&ConfigurationLookup::OwnThenMain {
                repository_root:      linked.path(),
                main_repository_root: main.path(),
            }),
            Err(ConfigError::FileSyntax(_, ref error)) if matches!(**error, ConfigError::InvalidValue { .. })
        ));
        assert_eq!(
            BerthConfig::read_file(&BerthConfig::path(main.path()))?,
            ConfigurationFilePresence::Missing
        );
        Ok(())
    }

    #[test]
    fn initialization_preserves_main_policy_without_reading_linked_policy()
    -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;
        write_configuration(main.path(), "release")?;
        let main_path = BerthConfig::path(main.path());
        let main_contents = fs::read_to_string(&main_path)?;
        write_configuration(linked.path(), "develop")?;
        fs::write(BerthConfig::path(linked.path()), "unknown = 1\n")?;

        assert_eq!(
            BerthConfig::initialize(&ConfigurationLookup::OwnThenMain {
                repository_root:      linked.path(),
                main_repository_root: main.path(),
            })?,
            InitializationState::Existing
        );
        assert_eq!(fs::read_to_string(main_path)?, main_contents);
        Ok(())
    }

    #[test]
    fn a_linked_worktree_without_its_own_file_reads_the_main_worktree()
    -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;
        write_configuration(main.path(), "release")?;

        let enrollment = BerthConfig::read(&ConfigurationLookup::OwnThenMain {
            repository_root:      linked.path(),
            main_repository_root: main.path(),
        })?;

        assert!(matches!(
            enrollment,
            Enrollment::Enrolled(configuration) if configuration.trunk == "release"
        ));
        Ok(())
    }

    #[test]
    fn invalid_trunk_keeps_one_diagnostic_for_each_caller() -> Result<(), Box<dyn std::error::Error>>
    {
        let config = BerthConfig {
            trunk: "bad branch".to_owned(),
            trunk_path: Some(PathBuf::from("/repo/.claude/config/berth.toml")),
            ..BerthConfig::default()
        };
        let reason = config
            .repository_trunk()
            .err()
            .ok_or("expected an invalid trunk")?;
        let expected = "Cannot parse the configured trunk branch at /repo/.claude/config/berth.toml: target `bad branch` is not a valid local branch";
        for verb in [
            CommandVerb::Init,
            CommandVerb::Claim,
            CommandVerb::Integrate,
        ] {
            let output = OutputEnvelope::invalid_input(verb, &reason);
            assert!(output.render_text().starts_with(expected));
            assert_eq!(
                serde_json::to_value(&output)?["message"],
                output.render_text()
            );
        }
        let error = || ConfigError::InvalidTrunk(reason.clone());
        let ledger = LedgerError::Config(error());
        for (verb, name) in [
            (CommandVerb::Release, "release"),
            (CommandVerb::Resolve, "resolve"),
        ] {
            let output = OutputEnvelope::ledger_error(verb, &ledger);
            assert_eq!(
                serde_json::to_value(output)?["message"],
                format!(
                    "cargo-berth {name} failed. {expected}. Correct the branch or configuration in berth.toml. Run `cargo-berth board --json`."
                )
            );
        }
        let output = ReconcileError::Config(error()).into_output(CommandVerb::Board);
        assert_eq!(
            serde_json::to_value(output)?["message"],
            format!(
                "cargo-berth board failed. {expected}. Correct the branch or configuration in berth.toml. Run `cargo-berth board --json`."
            )
        );
        let gate = GateError::invalid_trunk(reason);
        assert_eq!(gate.to_string(), expected);
        assert!(matches!(gate, GateError::Ledger(_)));
        Ok(())
    }

    #[test]
    fn invalid_trunk_names_the_file_that_supplied_it() -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;
        for root in [linked.path(), main.path()] {
            write_configuration(root, "bad branch")?;
            let Enrollment::Enrolled(config) =
                BerthConfig::read(&ConfigurationLookup::OwnThenMain {
                    repository_root:      linked.path(),
                    main_repository_root: main.path(),
                })?
            else {
                return Err("missing config".into());
            };
            assert_eq!(
                config.repository_trunk(),
                Err(format!(
                    "Cannot parse the configured trunk branch at {}: target `bad branch` is not a valid local branch",
                    BerthConfig::path(root).display()
                ))
            );
        }
        Ok(())
    }

    #[test]
    fn a_linked_worktree_with_its_own_file_uses_the_main_worktree_trunk()
    -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;
        write_configuration(main.path(), "release")?;
        write_configuration(linked.path(), "develop")?;

        let enrollment = BerthConfig::read(&ConfigurationLookup::OwnThenMain {
            repository_root:      linked.path(),
            main_repository_root: main.path(),
        })?;

        assert!(matches!(
            enrollment,
            Enrollment::Enrolled(configuration) if configuration.trunk == "release"
        ));
        Ok(())
    }

    #[test]
    fn a_linked_worktree_with_no_file_anywhere_names_the_main_worktree_path()
    -> Result<(), Box<dyn std::error::Error>> {
        let main = tempdir()?;
        let linked = tempdir()?;

        let enrollment = BerthConfig::read(&ConfigurationLookup::OwnThenMain {
            repository_root:      linked.path(),
            main_repository_root: main.path(),
        })?;

        assert_eq!(
            enrollment,
            Enrollment::Unconfigured {
                expected_configuration_path: BerthConfig::path(main.path()),
            }
        );
        Ok(())
    }

    #[test]
    fn io_error_preserves_the_operation_path_and_error_kind() {
        let config_error = ConfigError::io(
            "write",
            Path::new("/repo/.claude/berth.toml"),
            Error::new(ErrorKind::PermissionDenied, "configuration access denied"),
        );

        assert_eq!(
            config_error.to_string(),
            "Cannot write /repo/.claude/berth.toml: configuration access denied"
        );
        assert!(matches!(
            config_error,
            ConfigError::Io { error, .. } if error.kind() == ErrorKind::PermissionDenied
        ));
    }
}
