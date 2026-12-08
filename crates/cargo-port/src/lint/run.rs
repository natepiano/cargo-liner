use chrono::DateTime;
use chrono::FixedOffset;
use serde::Deserialize;
use serde::Serialize;
use tui_pane::parse_rfc3339_timestamp;

use super::command::LintCommand;
use super::command::LintCommandDuration;
use super::command::LintCommandExitCode;
use super::command::LintCommandStatus;
use crate::config::LintCommandConfig;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LintRunStatus {
    Running,
    Passed,
    Failed,
    /// The project's environment could not be prepared, so none of its lint
    /// commands ran. Distinct from `Failed`: nothing was found wrong with the
    /// code, because nothing examined it. Only `direnv exec` projects can
    /// reach this — see `crate::lint::runtime::command::env_probe`.
    EnvUnavailable,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "Option<String>", into = "Option<String>")]
pub enum LintRunFinishTime {
    #[default]
    NotRecorded,
    Recorded(String),
}

impl From<Option<String>> for LintRunFinishTime {
    fn from(value: Option<String>) -> Self { value.map_or(Self::NotRecorded, Self::Recorded) }
}

impl From<LintRunFinishTime> for Option<String> {
    fn from(value: LintRunFinishTime) -> Self {
        match value {
            LintRunFinishTime::Recorded(value) => Some(value),
            LintRunFinishTime::NotRecorded => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "Option<u64>", into = "Option<u64>")]
pub enum LintRunDuration {
    #[default]
    NotRecorded,
    MeasuredMilliseconds(u64),
}

impl From<Option<u64>> for LintRunDuration {
    fn from(value: Option<u64>) -> Self {
        value.map_or(Self::NotRecorded, Self::MeasuredMilliseconds)
    }
}

impl From<LintRunDuration> for Option<u64> {
    fn from(value: LintRunDuration) -> Self {
        match value {
            LintRunDuration::MeasuredMilliseconds(value) => Some(value),
            LintRunDuration::NotRecorded => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LintRun {
    pub run_id:        String,
    pub started_at:    String,
    #[serde(default)]
    pub finished_at:   LintRunFinishTime,
    #[serde(default)]
    pub duration_ms:   LintRunDuration,
    pub status:        LintRunStatus,
    pub commands:      Vec<LintCommand>,
    /// Total bytes of this run's archived command logs, summed once when the
    /// run is archived (see [`crate::lint::history::archive_run_output`]) and
    /// persisted on the history line. Reading it back is O(1) — the UI no
    /// longer walks every run's directory at startup to size the list.
    #[serde(default)]
    pub archive_bytes: u64,
}

pub(super) enum LintRunTimestamp {
    Recorded(DateTime<FixedOffset>),
    Unavailable,
}

impl LintRun {
    pub(super) fn effective_timestamp(&self) -> LintRunTimestamp {
        let finished_at = match &self.finished_at {
            LintRunFinishTime::Recorded(value) => parse_rfc3339_timestamp(value).ok(),
            LintRunFinishTime::NotRecorded => None,
        };
        finished_at
            .or_else(|| parse_rfc3339_timestamp(&self.started_at).ok())
            .map_or(LintRunTimestamp::Unavailable, LintRunTimestamp::Recorded)
    }

    /// Create a `Running` record with one `Pending` entry per command.
    /// `run_id` names the directory at `runs/{run_id}`.
    /// Sanitize `run_id` because Windows paths cannot contain the colons in an RFC 3339 timestamp.
    /// `started_at` keeps the original timestamp.
    pub(super) fn pending(commands: &[LintCommandConfig], started_at: String) -> Self {
        Self {
            run_id: tui_pane::ascii_filename_component(&started_at),
            started_at,
            finished_at: LintRunFinishTime::NotRecorded,
            duration_ms: LintRunDuration::NotRecorded,
            status: LintRunStatus::Running,
            commands: commands
                .iter()
                .enumerate()
                .map(|(index, command)| LintCommand::pending(command, index))
                .collect(),
            archive_bytes: 0,
        }
    }

    pub(super) fn record_command_completion(
        &mut self,
        index: usize,
        status: LintCommandStatus,
        duration: LintCommandDuration,
        exit_code: LintCommandExitCode,
    ) {
        if let Some(command) = self.commands.get_mut(index) {
            command.record_completion(status, duration, exit_code);
        }
    }

    pub(super) fn finish(
        &mut self,
        status: LintRunStatus,
        finished_at: LintRunFinishTime,
        duration: LintRunDuration,
    ) {
        self.status = status;
        self.finished_at = finished_at;
        self.duration_ms = duration;
    }

    /// Insert the failed probe before the configured commands. Its log contains the direnv output.
    /// Mark each configured command as `Skipped` because it did not run or produce a log.
    #[cfg(not(windows))]
    pub(super) fn record_env_unavailable(
        &mut self,
        probe_display: String,
        duration: LintCommandDuration,
        exit_code: LintCommandExitCode,
    ) {
        for command in &mut self.commands {
            command.skip();
        }
        self.commands.insert(
            0,
            LintCommand::failed_probe(probe_display, duration, exit_code),
        );
    }
}

#[cfg(test)]
pub(super) fn lint_run_fixture(status: LintRunStatus) -> LintRun {
    LintRun {
        run_id: "run-1".to_string(),
        started_at: "2026-03-30T14:22:01-05:00".to_string(),
        finished_at: LintRunFinishTime::Recorded("2026-03-30T14:22:18-05:00".to_string()),
        duration_ms: LintRunDuration::MeasuredMilliseconds(17_000),
        status,
        commands: Vec::new(),
        archive_bytes: 0,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn named_fields_preserve_legacy_json_values() -> serde_json::Result<()> {
        let legacy = json!({
            "run_id": "legacy",
            "started_at": "2026-04-24T12:00:00Z",
            "finished_at": "legacy malformed timestamp",
            "duration_ms": u64::MAX,
            "status": "passed",
            "commands": [{
                "name": "check",
                "command": "cargo check",
                "status": "passed",
                "duration_ms": 0,
                "exit_code": i32::MIN,
                "log_file": "check.log"
            }],
            "archive_bytes": 0
        });
        let run: LintRun = serde_json::from_value(legacy.clone())?;
        assert_eq!(
            run.finished_at,
            LintRunFinishTime::Recorded("legacy malformed timestamp".to_string())
        );
        assert_eq!(
            run.duration_ms,
            LintRunDuration::MeasuredMilliseconds(u64::MAX)
        );
        assert_eq!(
            run.commands[0].duration_ms,
            LintCommandDuration::MeasuredMilliseconds(0)
        );
        assert_eq!(
            run.commands[0].exit_code,
            LintCommandExitCode::Recorded(i32::MIN)
        );
        assert_eq!(serde_json::to_value(run)?, legacy);
        Ok(())
    }

    #[test]
    fn missing_and_null_fields_remain_unrecorded() -> serde_json::Result<()> {
        let missing = json!({
            "run_id": "legacy",
            "started_at": "2026-04-24T12:00:00Z",
            "status": "passed",
            "commands": [{
                "name": "check",
                "command": "cargo check",
                "status": "pending",
                "log_file": "check.log"
            }]
        });
        let mut null_fields = missing.clone();
        null_fields["finished_at"] = json!(null);
        null_fields["duration_ms"] = json!(null);
        null_fields["commands"][0]["duration_ms"] = json!(null);
        null_fields["commands"][0]["exit_code"] = json!(null);
        let absent: LintRun = serde_json::from_value(missing)?;
        let explicit: LintRun = serde_json::from_value(null_fields)?;
        assert_eq!(absent, explicit);
        assert_eq!(absent.finished_at, LintRunFinishTime::NotRecorded);
        assert_eq!(absent.duration_ms, LintRunDuration::NotRecorded);
        assert_eq!(
            absent.commands[0].duration_ms,
            LintCommandDuration::NotRecorded
        );
        assert_eq!(
            absent.commands[0].exit_code,
            LintCommandExitCode::NotRecorded
        );
        let serialized = serde_json::to_value(absent)?;
        assert!(serialized["finished_at"].is_null());
        assert!(serialized["duration_ms"].is_null());
        assert!(serialized["commands"][0]["duration_ms"].is_null());
        assert!(serialized["commands"][0]["exit_code"].is_null());
        Ok(())
    }
}
