use serde::Deserialize;
use serde::Serialize;
use tui_pane::ascii_trimmed_filename_stem;

#[cfg(not(windows))]
use super::constants::ENV_PROBE_NAME;
use crate::config::LintCommandConfig;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LintCommandStatus {
    Pending,
    Passed,
    Failed,
    /// The run ended before this command started, so it has no result and no
    /// log. Written when the environment probe fails.
    Skipped,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "Option<u64>", into = "Option<u64>")]
pub enum LintCommandDuration {
    #[default]
    NotRecorded,
    MeasuredMilliseconds(u64),
}

impl From<Option<u64>> for LintCommandDuration {
    fn from(value: Option<u64>) -> Self {
        value.map_or(Self::NotRecorded, Self::MeasuredMilliseconds)
    }
}

impl From<LintCommandDuration> for Option<u64> {
    fn from(value: LintCommandDuration) -> Self {
        match value {
            LintCommandDuration::MeasuredMilliseconds(value) => Some(value),
            LintCommandDuration::NotRecorded => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "Option<i32>", into = "Option<i32>")]
pub enum LintCommandExitCode {
    #[default]
    NotRecorded,
    Recorded(i32),
}

impl From<Option<i32>> for LintCommandExitCode {
    fn from(value: Option<i32>) -> Self { value.map_or(Self::NotRecorded, Self::Recorded) }
}

impl From<LintCommandExitCode> for Option<i32> {
    fn from(value: LintCommandExitCode) -> Self {
        match value {
            LintCommandExitCode::Recorded(value) => Some(value),
            LintCommandExitCode::NotRecorded => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LintCommand {
    pub name:        String,
    pub command:     String,
    pub status:      LintCommandStatus,
    #[serde(default)]
    pub duration_ms: LintCommandDuration,
    #[serde(default)]
    pub exit_code:   LintCommandExitCode,
    pub log_file:    String,
}

impl LintCommand {
    pub(super) fn pending(command: &LintCommandConfig, index: usize) -> Self {
        let label = CommandLabel::from(command.name.as_str());
        let log_name = command_log_name(label, index);
        Self {
            name:        match label {
                CommandLabel::Automatic => log_name.clone(),
                CommandLabel::Explicit(name) => name.to_string(),
            },
            command:     command.command.clone(),
            status:      LintCommandStatus::Pending,
            duration_ms: LintCommandDuration::NotRecorded,
            exit_code:   LintCommandExitCode::NotRecorded,
            log_file:    rolling_log_file_name(&log_name),
        }
    }

    pub(super) fn rolling_log_file_name(name: &str, index: usize) -> String {
        rolling_log_file_name(&command_log_name(CommandLabel::from(name), index))
    }

    pub(super) const fn record_completion(
        &mut self,
        status: LintCommandStatus,
        duration: LintCommandDuration,
        exit_code: LintCommandExitCode,
    ) {
        self.status = status;
        self.duration_ms = duration;
        self.exit_code = exit_code;
    }

    #[cfg(not(windows))]
    pub(super) fn failed_probe(
        command: String,
        duration: LintCommandDuration,
        exit_code: LintCommandExitCode,
    ) -> Self {
        Self {
            name: ENV_PROBE_NAME.to_string(),
            command,
            status: LintCommandStatus::Failed,
            duration_ms: duration,
            exit_code,
            log_file: rolling_log_file_name(ENV_PROBE_NAME),
        }
    }

    #[cfg(not(windows))]
    pub(super) const fn skip(&mut self) {
        self.status = LintCommandStatus::Skipped;
        self.duration_ms = LintCommandDuration::NotRecorded;
        self.exit_code = LintCommandExitCode::NotRecorded;
    }
}

/// `CommandLabel` shares explicit or automatic naming between display and log paths.
#[derive(Clone, Copy)]
enum CommandLabel<'a> {
    Explicit(&'a str),
    Automatic,
}

impl<'a> From<&'a str> for CommandLabel<'a> {
    fn from(name: &'a str) -> Self {
        let name = name.trim();
        if name.is_empty() {
            Self::Automatic
        } else {
            Self::Explicit(name)
        }
    }
}

fn command_log_name(label: CommandLabel<'_>, index: usize) -> String {
    let base = match label {
        CommandLabel::Automatic => format!("command-{}", index + 1),
        CommandLabel::Explicit(name) => name.to_string(),
    };
    let sanitized = ascii_trimmed_filename_stem(&base);
    if sanitized.is_empty() {
        format!("command-{}", index + 1)
    } else {
        sanitized
    }
}

fn rolling_log_file_name(log_name: &str) -> String { format!("{log_name}-latest.log") }

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::LintCommand;
    use super::LintCommandDuration;
    use super::LintCommandExitCode;

    #[test]
    fn named_fields_preserve_legacy_json_values() -> serde_json::Result<()> {
        let legacy = json!({
            "name": "check",
            "command": "cargo check",
            "status": "passed",
            "duration_ms": 0,
            "exit_code": i32::MIN,
            "log_file": "check.log"
        });
        let command: LintCommand = serde_json::from_value(legacy.clone())?;
        assert_eq!(
            command.duration_ms,
            LintCommandDuration::MeasuredMilliseconds(0)
        );
        assert_eq!(command.exit_code, LintCommandExitCode::Recorded(i32::MIN));
        assert_eq!(serde_json::to_value(command)?, legacy);
        Ok(())
    }

    #[test]
    fn missing_and_null_fields_remain_unrecorded() -> serde_json::Result<()> {
        let missing = json!({
            "name": "check",
            "command": "cargo check",
            "status": "pending",
            "log_file": "check.log"
        });
        let mut null_fields = missing.clone();
        null_fields["duration_ms"] = json!(null);
        null_fields["exit_code"] = json!(null);
        let absent: LintCommand = serde_json::from_value(missing)?;
        let explicit: LintCommand = serde_json::from_value(null_fields)?;
        assert_eq!(absent, explicit);
        assert_eq!(absent.duration_ms, LintCommandDuration::NotRecorded);
        assert_eq!(absent.exit_code, LintCommandExitCode::NotRecorded);
        Ok(())
    }
}
