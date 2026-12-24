use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use crate::constants::CARGO_COMMAND_NAME;
use crate::constants::CLIPPY_LINT_COMMAND_NAME;
use crate::constants::DEFAULT_CLIPPY_LINT_COMMAND;

/// The name and command text for one configured lint command.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintCommandConfig {
    #[serde(default)]
    pub name:    String,
    #[serde(default)]
    pub command: String,
}

enum LintCommandResolution {
    UnrecognizedBuiltin,
    Command(LintCommandConfig),
}

pub(crate) fn default_clippy_lint_command() -> LintCommandConfig {
    LintCommandConfig {
        name:    CLIPPY_LINT_COMMAND_NAME.to_string(),
        command: DEFAULT_CLIPPY_LINT_COMMAND.to_string(),
    }
}

fn builtin_lint_command(name: &str) -> LintCommandResolution {
    match name.trim().to_ascii_lowercase().as_str() {
        CLIPPY_LINT_COMMAND_NAME => LintCommandResolution::Command(default_clippy_lint_command()),
        _ => LintCommandResolution::UnrecognizedBuiltin,
    }
}

fn infer_lint_command_name(command: &str) -> String {
    let mut parts = command.split_whitespace();
    let Some(first) = parts.next() else {
        return String::new();
    };

    if first == CARGO_COMMAND_NAME {
        if let Some(second) = parts.next()
            && !second.starts_with('-')
        {
            return second.to_string();
        }
        return CARGO_COMMAND_NAME.to_string();
    }

    Path::new(first)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(first)
        .to_string()
}

fn normalize_lint_command(command: &LintCommandConfig) -> LintCommandResolution {
    let name = command.name.trim();
    let command_str = command.command.trim();

    if command_str.is_empty() {
        return builtin_lint_command(name);
    }

    LintCommandResolution::Command(LintCommandConfig {
        name:    if name.is_empty() {
            infer_lint_command_name(command_str)
        } else {
            name.to_string()
        },
        command: command_str.to_string(),
    })
}

pub(crate) fn normalize_lint_commands(
    lint_command_configs: &[LintCommandConfig],
) -> Vec<LintCommandConfig> {
    lint_command_configs
        .iter()
        .filter_map(|command| match normalize_lint_command(command) {
            LintCommandResolution::UnrecognizedBuiltin => None,
            LintCommandResolution::Command(command) => Some(command),
        })
        .collect()
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use crate::config::CargoPortConfig;

    #[test]
    fn normalize_config_resolves_builtin_name_only_commands() {
        let table = toml::from_str("[[lint.commands]]\nname = \"clippy\"").expect("table");
        let cargo_port_config = CargoPortConfig::from_table(&table).expect("normalize config");

        assert_eq!(cargo_port_config.lint.commands.len(), 1);
        assert_eq!(cargo_port_config.lint.commands[0].name, "clippy");
        assert!(
            cargo_port_config.lint.commands[0]
                .command
                .contains("cargo clippy")
        );
    }

    #[test]
    fn normalize_config_names_raw_commands() {
        let table =
            toml::from_str("[[lint.commands]]\ncommand = \"cargo fmt --check\"").expect("table");
        let cargo_port_config = CargoPortConfig::from_table(&table).expect("normalize config");

        assert_eq!(cargo_port_config.lint.commands.len(), 1);
        assert_eq!(cargo_port_config.lint.commands[0].name, "fmt");
        assert_eq!(
            cargo_port_config.lint.commands[0].command,
            "cargo fmt --check"
        );
    }
}
