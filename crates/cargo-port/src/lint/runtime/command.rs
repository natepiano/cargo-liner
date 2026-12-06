use tui_pane::PERF_LOG_TARGET;
#[cfg(not(windows))]
use tui_pane::ShellEnvironment;
use tui_pane::ascii_trimmed_filename_stem;
use tui_pane::build_shell_command;
use tui_pane::isolate_process_group;
#[cfg(not(windows))]
use tui_pane::shell_command_display;
use tui_pane::shell_environment;

use super::AbsolutePath;
use super::Arc;
use super::AtomicU8;
use super::BackgroundMsg;
use super::BufRead;
use super::BufReader;
use super::CARGO_TOML;
use super::CachedLintStatus;
use super::ChildSlot;
use super::DEFER_EXIT_CODE;
use super::DateTime;
use super::ExitStatus;
use super::FILE_LOCK_WAIT_MARKER;
use super::FixedOffset;
use super::HashMap;
use super::Instant;
use super::LatestLintRecord;
use super::LintCommand;
use super::LintCommandConfig;
use super::LintCommandStatus;
use super::LintRun;
use super::LintRunOrigin;
use super::LintRunPhase;
use super::LintRunStatus;
use super::LintStatus;
use super::Local;
use super::Mutex;
use super::Ordering;
use super::Path;
use super::Read;
use super::Sender;
use super::Stdio;
use super::artifacts;
use super::cache_size_index;
use super::handle::LintChildOwnership;
use super::history;
use super::io;
use super::io::ErrorKind;
use super::paths;
use super::project_still_runnable;
use super::read_status_from_disk;
use super::status;
use super::supervisor::PauseState;
use super::thread;
#[cfg(all(test, not(windows)))]
use crate::constants::ENVRC;
use crate::lint::LintCommandDuration;
use crate::lint::LintCommandExitCode;
use crate::lint::LintRunDuration;
use crate::lint::LintRunFinishTime;
#[cfg(not(windows))]
use crate::lint::constants::ENV_PROBE_COMMAND;
#[cfg(not(windows))]
use crate::lint::constants::ENV_PROBE_NAME;
use crate::lint::history::CacheRetentionPolicy;

pub(super) struct RunCommandsConfig<'a> {
    pub(super) cache_root:      &'a Path,
    pub(super) commands:        &'a [LintCommandConfig],
    pub(super) cache_retention: CacheRetentionPolicy,
    /// Checked between commands so a global or project pause kills the run
    /// mid-flight and leaves no terminal record.
    pub(super) pause_state:     &'a PauseState,
}

/// How [`run_commands_for_project`] left the project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunAttempt {
    /// The run finished, or was dropped because the project went away or a
    /// pause killed it.
    Ended,
    /// A command exited with `DEFER_EXIT_CODE`. The prior `latest.json` is
    /// back in place, no history entry was written, and the caller schedules a
    /// retry.
    Deferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommandOutcome {
    Passed,
    Failed,
    /// The command exited with `DEFER_EXIT_CODE`: "not now", not a finding.
    Deferred,
}

impl From<ExitStatus> for CommandOutcome {
    fn from(status: ExitStatus) -> Self {
        if status.success() {
            Self::Passed
        } else if status.code() == Some(DEFER_EXIT_CODE) {
            Self::Deferred
        } else {
            Self::Failed
        }
    }
}

enum CommandTermination {
    Exited(i32),
    TerminatedWithoutCode,
    SpawnFailed,
    WaitFailed,
    ChildUnavailable,
}

impl CommandTermination {
    const fn recorded_exit_code(&self) -> LintCommandExitCode {
        match self {
            Self::Exited(code) => LintCommandExitCode::Recorded(*code),
            Self::TerminatedWithoutCode
            | Self::SpawnFailed
            | Self::WaitFailed
            | Self::ChildUnavailable => LintCommandExitCode::NotRecorded,
        }
    }
}

struct CommandExecution {
    outcome:     CommandOutcome,
    termination: CommandTermination,
    duration_ms: u64,
}

enum LintEnvironmentReadiness {
    Ready,
    #[cfg(not(windows))]
    Unavailable(CommandExecution),
}

enum LintPhaseTransition {
    Unchanged,
    Changed(LintRunPhase),
}

/// Which of a command's two output pipes a scanned line arrived on. Each pipe
/// tracks its own blocked state, so a line on one cannot clear a wait still in
/// force on the other.
#[derive(Clone, Copy)]
enum OutputStream {
    Stdout,
    Stderr,
}

impl OutputStream {
    const fn bit(self) -> u8 {
        match self {
            Self::Stdout => 1,
            Self::Stderr => 1 << 1,
        }
    }
}

/// Lock-free per-pipe blocked state for one lint run, shared by both output
/// reader threads. The combined phase is [`LintRunPhase::Blocked`] while either
/// pipe's most recent line matched [`FILE_LOCK_WAIT_MARKER`]. The bitmask is an
/// implementation detail; every method speaks `LintRunPhase`.
#[derive(Clone, Default)]
struct LintPipeWaitState(Arc<AtomicU8>);

impl LintPipeWaitState {
    /// Records `phase` for `stream`, returning the combined phase only when it
    /// changed — the caller publishes on transitions, not on every line.
    fn record(&self, stream: OutputStream, phase: LintRunPhase) -> LintPhaseTransition {
        let (before, after) = match phase {
            LintRunPhase::Blocked => {
                let before = self.0.fetch_or(stream.bit(), Ordering::Relaxed);
                (before, before | stream.bit())
            },
            LintRunPhase::Executing => {
                let before = self.0.fetch_and(!stream.bit(), Ordering::Relaxed);
                (before, before & !stream.bit())
            },
        };
        let after_phase = Self::phase(after);
        if Self::phase(before) == after_phase {
            LintPhaseTransition::Unchanged
        } else {
            LintPhaseTransition::Changed(after_phase)
        }
    }

    /// Clears both pipes as a command ends, returning the combined phase only
    /// when that was a change. A command killed while cargo was still waiting
    /// would otherwise leave the run stuck red.
    fn clear(&self) -> LintPhaseTransition {
        if self.0.swap(0, Ordering::Relaxed) == 0 {
            LintPhaseTransition::Unchanged
        } else {
            LintPhaseTransition::Changed(LintRunPhase::Executing)
        }
    }

    const fn phase(mask: u8) -> LintRunPhase {
        if mask == 0 {
            LintRunPhase::Executing
        } else {
            LintRunPhase::Blocked
        }
    }
}

/// Publishes [`LintRunPhase`] transitions straight from a command's output
/// reader threads, so every lint spinner for the project turns red the moment
/// cargo starts waiting on a file lock instead of at the next terminal write.
///
/// This bypasses [`publish_status`] deliberately: the status cache holds
/// historical results only and never accepts `Running`, so there is nothing to
/// update there.
#[derive(Clone)]
struct PhaseReporter {
    project_root:  AbsolutePath,
    started_at:    DateTime<FixedOffset>,
    origin:        LintRunOrigin,
    background_tx: Sender<BackgroundMsg>,
    phase:         LintPipeWaitState,
}

impl PhaseReporter {
    fn record(&self, stream: OutputStream, phase: LintRunPhase) {
        if let LintPhaseTransition::Changed(combined) = self.phase.record(stream, phase) {
            self.publish(combined);
        }
    }

    fn clear(&self) {
        if let LintPhaseTransition::Changed(combined) = self.phase.clear() {
            self.publish(combined);
        }
    }

    fn publish(&self, phase: LintRunPhase) {
        let _ = self.background_tx.send(BackgroundMsg::LintStatus {
            path:   self.project_root.clone(),
            status: LintStatus::Running(self.started_at, phase),
            origin: self.origin,
        });
    }
}

/// Clears a stranded `Running` `latest.json` if the run never reaches its
/// terminal write — an early return, a panic, or the worker being joined
/// mid-command when the app shuts down. A completed run has already rewritten
/// the marker to `Passed`/`Failed`, so the drop is a no-op for it. Without
/// this, a run interrupted between the initial `Running` write and the
/// terminal write strands the marker for cargo-port's own status read
/// (`read_status_from_disk`) and the lint status it shows.
struct RunFinalizeGuard<'a> {
    cache_root:    &'a Path,
    project_root:  &'a Path,
    status_cache:  &'a Arc<Mutex<HashMap<String, CachedLintStatus>>>,
    background_tx: &'a Sender<BackgroundMsg>,
    origin:        LintRunOrigin,
}

impl RunFinalizeGuard<'_> {
    /// Publish `status` for the run's project under the run's origin.
    fn publish(&self, status: LintStatus) {
        publish_status(
            self.status_cache,
            self.project_root,
            status,
            self.background_tx,
            self.origin,
        );
    }
}

impl Drop for RunFinalizeGuard<'_> {
    fn drop(&mut self) {
        match clear_latest_if_running_under(self.cache_root, self.project_root) {
            Ok(LatestRunCleanup::Cleared) => self.publish(
                read_status_from_disk(self.cache_root, self.project_root).into_lint_status(),
            ),
            Ok(LatestRunCleanup::Retained) | Err(_) => {},
        }
    }
}

enum CommandsResult {
    AllPassed,
    SomeFailed,
    /// The environment probe failed, so no lint command ran. Reported apart
    /// from `SomeFailed` because nothing examined the code.
    #[cfg(not(windows))]
    EnvUnavailable,
    ProjectRemoved,
    /// Lint was paused mid-run; the child was killed. The caller leaves no
    /// terminal record so the project reverts to its prior status.
    Interrupted,
    /// A command exited with `DEFER_EXIT_CODE`; the commands after it did not
    /// run.
    Deferred,
}

/// The values every command in one lint run shares — everything
/// [`run_command`] needs beyond the command line and its index.
struct CommandContext<'a> {
    project_root:  &'a Path,
    manifest_path: &'a Path,
    cache_root:    &'a Path,
    output_dir:    &'a Path,
    child_slot:    &'a ChildSlot,
    reporter:      &'a PhaseReporter,
}

enum LatestRunCleanup {
    Cleared,
    Retained,
}

/// `RunFinalizeGuard::drop` calls this function to finalize interrupted runs.
/// Shutdown, an early return, or a panic can leave a run without a terminal record.
/// Remove `latest.json` only when `LintRunStatus` is `Running`.
/// Preserve `latest.json` for completed runs.
fn clear_latest_if_running_under(
    cache_root: &Path,
    project_root: &Path,
) -> io::Result<LatestRunCleanup> {
    let path = paths::latest_path_under(cache_root, project_root);
    let LatestLintRecord::Readable(run) = artifacts::read_latest_file(&path) else {
        return Ok(LatestRunCleanup::Retained);
    };
    if matches!(run.status, LintRunStatus::Running) {
        artifacts::clear_latest_under(cache_root, project_root)?;
        return Ok(LatestRunCleanup::Cleared);
    }
    Ok(LatestRunCleanup::Retained)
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

/// Build the initial `Running` run record with one `Pending` entry per
/// command. The run id doubles as the `runs/{run_id}` archive directory name,
/// so it is sanitized to be path-safe — the raw RFC3339 timestamp has `:`,
/// which is illegal on Windows. `started_at` keeps the unsanitized timestamp.
pub(super) fn build_pending_run(commands: &[LintCommandConfig], started_at_str: String) -> LintRun {
    LintRun {
        run_id:        paths::sanitize_run_id(&started_at_str),
        started_at:    started_at_str,
        finished_at:   LintRunFinishTime::NotRecorded,
        duration_ms:   LintRunDuration::NotRecorded,
        status:        LintRunStatus::Running,
        commands:      commands
            .iter()
            .enumerate()
            .map(|(index, command)| {
                let label = CommandLabel::from(command.name.as_str());
                let log_name = command_log_name(label, index);
                LintCommand {
                    name:        match label {
                        CommandLabel::Automatic => log_name.clone(),
                        CommandLabel::Explicit(name) => name.to_string(),
                    },
                    command:     command.command.clone(),
                    status:      LintCommandStatus::Pending,
                    duration_ms: LintCommandDuration::NotRecorded,
                    exit_code:   LintCommandExitCode::NotRecorded,
                    log_file:    format!("{log_name}-latest.log"),
                }
            })
            .collect(),
        archive_bytes: 0,
    }
}

pub(in crate::lint) fn write_latest_under(
    cache_root: &Path,
    project_root: &Path,
    run: &LintRun,
) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(run)
        .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;
    artifacts::write_latest_bytes_under(cache_root, project_root, &json)
}

/// The bytes of `latest.json` as they are on disk, or
/// `PriorLatestRecord::Absent` when the project has none. Paired with
/// [`restore_latest_under`] to put a record back exactly.
enum PriorLatestRecord {
    /// The project had no `latest.json`.
    Absent,
    /// The exact bytes of the prior `latest.json`.
    Bytes(Vec<u8>),
}

/// `latest.json` as it was before a run, saved so a deferral can put it back.
fn read_latest_bytes_under(
    cache_root: &Path,
    project_root: &Path,
) -> io::Result<PriorLatestRecord> {
    match std::fs::read(paths::latest_path_under(cache_root, project_root)) {
        Ok(bytes) => Ok(PriorLatestRecord::Bytes(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(PriorLatestRecord::Absent),
        Err(err) => Err(err),
    }
}

/// Put back the `latest.json` [`read_latest_bytes_under`] returned: rewrite
/// those bytes, or remove the file when there were none.
fn restore_latest_under(
    cache_root: &Path,
    project_root: &Path,
    prior_latest: &PriorLatestRecord,
) -> io::Result<()> {
    match prior_latest {
        PriorLatestRecord::Absent => artifacts::clear_latest_under(cache_root, project_root),
        PriorLatestRecord::Bytes(bytes) => {
            artifacts::write_latest_bytes_under(cache_root, project_root, bytes)
        },
    }
}

pub(super) fn run_commands_for_project(
    project_root: &Path,
    project_label: &str,
    config: &RunCommandsConfig<'_>,
    status_cache: &Arc<Mutex<HashMap<String, CachedLintStatus>>>,
    background_tx: &Sender<BackgroundMsg>,
    child_slot: &ChildSlot,
    origin: LintRunOrigin,
) -> io::Result<RunAttempt> {
    if !project_still_runnable(project_root) {
        return Ok(RunAttempt::Ended);
    }

    let cache_root = config.cache_root;
    let commands = config.commands;
    let cache_retention = config.cache_retention;
    let output_dir = paths::output_dir_under(cache_root, project_root);
    std::fs::create_dir_all(&output_dir)?;
    let run_started = Instant::now();
    let started_at = Local::now().fixed_offset();
    let mut run = build_pending_run(commands, started_at.to_rfc3339());
    // Read `prior_latest` with `read_latest_bytes_under` before
    // `write_latest_under` stores `LintRunStatus::Running`, so deferral can
    // restore the prior bytes exactly.
    let prior_latest = read_latest_bytes_under(cache_root, project_root)?;
    write_latest_under(cache_root, project_root, &run)?;
    let finalize = RunFinalizeGuard {
        cache_root,
        project_root,
        status_cache,
        background_tx,
        origin,
    };
    tracing::trace!(
        target: PERF_LOG_TARGET,
        path = project_label,
        abs_path = %project_root.display(),
        origin = ?origin,
        "lint_run_started"
    );
    finalize.publish(status::read_status_under(cache_root, project_root));

    let result = execute_commands(
        &CommandContext {
            project_root,
            manifest_path: &project_root.join(CARGO_TOML),
            cache_root,
            output_dir: &output_dir,
            child_slot,
            reporter: &PhaseReporter {
                project_root: AbsolutePath::from(project_root),
                started_at,
                origin,
                background_tx: background_tx.clone(),
                phase: LintPipeWaitState::default(),
            },
        },
        commands,
        &mut run,
        config.pause_state,
    )?;
    run.status = match result {
        CommandsResult::AllPassed => LintRunStatus::Passed,
        CommandsResult::SomeFailed => LintRunStatus::Failed,
        #[cfg(not(windows))]
        CommandsResult::EnvUnavailable => LintRunStatus::EnvUnavailable,
        CommandsResult::ProjectRemoved => {
            let _ = artifacts::clear_latest_under(cache_root, project_root);
            finalize.publish(LintStatus::NoLog);
            return Ok(RunAttempt::Ended);
        },
        CommandsResult::Interrupted => {
            // `CommandsResult::Interrupted` means a pause stopped this
            // source-change run before its outcome was known, so the prior
            // terminal status is stale. `artifacts::clear_latest_under`
            // removes `LintRunStatus::Running`, making `RunFinalizeGuard::drop`
            // a no-op, then `finalize.publish` sends `LintStatus::Stale`.
            // The supervisor retains the project through `remember_catch_up`
            // and retries it on resume.
            let _ = artifacts::clear_latest_under(cache_root, project_root);
            finalize.publish(LintStatus::Stale);
            return Ok(RunAttempt::Ended);
        },
        CommandsResult::Deferred => {
            // `restore_latest_under` restores a terminal record, so the
            // `RunFinalizeGuard` drop is a no-op. Its `LintRun::started_at` predates
            // this run, so another instance waiting on the run lock never adopts the
            // deferral as a result.
            restore_latest_under(cache_root, project_root, &prior_latest)?;
            finalize.publish(LintStatus::Waiting);
            return Ok(RunAttempt::Deferred);
        },
    };
    run.finished_at = LintRunFinishTime::Recorded(Local::now().to_rfc3339());
    run.duration_ms = LintRunDuration::MeasuredMilliseconds(
        u64::try_from(run_started.elapsed().as_millis()).unwrap_or(u64::MAX),
    );

    write_terminal_run(
        cache_root,
        project_root,
        run,
        cache_retention,
        background_tx,
    )?;
    finalize.publish(status::read_status_under(cache_root, project_root));
    Ok(RunAttempt::Ended)
}

/// Persist a finished run: archive its logs to the per-run directory, write
/// the terminal `latest.json`, then append to history. Archiving and the
/// history append are best-effort — on archive failure the un-archived run is
/// kept (its `log_file` still points at the rolling `*-latest.log`, which
/// exists). The terminal `latest.json` write is the one that must land, so an
/// archive error never strands the run at `Running` and spins the UI forever.
fn write_terminal_run(
    cache_root: &Path,
    project_root: &Path,
    mut run: LintRun,
    cache_retention: CacheRetentionPolicy,
    background_tx: &Sender<BackgroundMsg>,
) -> io::Result<()> {
    match history::archive_run_output(cache_root, project_root, &run) {
        Ok(archived) => run = archived,
        Err(err) => tracing::warn!(
            path = %project_root.display(),
            error = %err,
            "lint_archive_failed"
        ),
    }
    write_latest_under(cache_root, project_root, &run)?;
    match history::append_history_under(cache_root, project_root, &run, cache_retention) {
        Ok(prune_stats) if prune_stats.runs_evicted > 0 => {
            let _ = background_tx.send(BackgroundMsg::LintCachePruned {
                runs_evicted:    prune_stats.runs_evicted,
                bytes_reclaimed: prune_stats.bytes_reclaimed,
            });
        },
        Ok(_) => {},
        Err(err) => tracing::warn!(
            path = %project_root.display(),
            error = %err,
            "lint_history_append_failed"
        ),
    }
    Ok(())
}

fn execute_commands(
    context: &CommandContext<'_>,
    commands: &[LintCommandConfig],
    run: &mut LintRun,
    pause_state: &PauseState,
) -> io::Result<CommandsResult> {
    let project_root = context.project_root;
    // `env_probe` spawns a child, so `project_still_runnable` and
    // `PauseState::is_project_paused` guard it as they guard `run_command`:
    // deletion or pause between scheduling and start runs nothing.
    if !project_still_runnable(project_root) {
        return Ok(CommandsResult::ProjectRemoved);
    }
    if pause_state.is_project_paused(&AbsolutePath::from(project_root)) {
        return Ok(CommandsResult::Interrupted);
    }
    #[cfg(windows)]
    let LintEnvironmentReadiness::Ready = env_probe(context)?;
    #[cfg(not(windows))]
    if let LintEnvironmentReadiness::Unavailable(execution) = env_probe(context)? {
        record_env_unavailable(run, project_root, &execution);
        return Ok(CommandsResult::EnvUnavailable);
    }
    let mut commands_result = CommandsResult::AllPassed;
    for (index, command) in commands.iter().enumerate() {
        if !project_still_runnable(project_root) {
            return Ok(CommandsResult::ProjectRemoved);
        }
        if pause_state.is_project_paused(&AbsolutePath::from(project_root)) {
            return Ok(CommandsResult::Interrupted);
        }
        let cmd_started = Instant::now();
        let execution = run_command(context, command, index)?;
        tracing::trace!(
            target: PERF_LOG_TARGET,
            command = %command.name,
            duration_ms = tui_pane::perf_log_ms(cmd_started.elapsed().as_millis()),
            success = match execution.outcome {
                CommandOutcome::Passed => true,
                CommandOutcome::Failed | CommandOutcome::Deferred => false,
            },
            path = %project_root.display(),
            "lint_command_finished"
        );
        let command_status = match execution.outcome {
            CommandOutcome::Passed => LintCommandStatus::Passed,
            CommandOutcome::Failed => {
                commands_result = CommandsResult::SomeFailed;
                LintCommandStatus::Failed
            },
            CommandOutcome::Deferred => {
                tracing::debug!(
                    command = %command.name,
                    path = %project_root.display(),
                    "lint_command_deferred"
                );
                return Ok(CommandsResult::Deferred);
            },
        };
        if let Some(command_run) = run.commands.get_mut(index) {
            command_run.status = command_status;
            command_run.duration_ms =
                LintCommandDuration::MeasuredMilliseconds(execution.duration_ms);
            command_run.exit_code = execution.termination.recorded_exit_code();
        }
        write_latest_under(context.cache_root, project_root, run)?;
    }
    if !project_still_runnable(project_root) {
        return Ok(CommandsResult::ProjectRemoved);
    }
    if pause_state.is_project_paused(&AbsolutePath::from(project_root)) {
        return Ok(CommandsResult::Interrupted);
    }
    Ok(commands_result)
}

pub(super) fn publish_status(
    status_cache: &Arc<Mutex<HashMap<String, CachedLintStatus>>>,
    project_root: &Path,
    status: LintStatus,
    background_tx: &Sender<BackgroundMsg>,
    origin: LintRunOrigin,
) {
    if let Ok(mut statuses) = status_cache.lock() {
        let key = paths::project_key(project_root);
        match status {
            LintStatus::Passed(_) | LintStatus::Failed(_) | LintStatus::EnvUnavailable(_) => {
                // `LintStatus::Passed`, `LintStatus::Failed` and `LintStatus::EnvUnavailable` lack
                // the run's start. Remove the `statuses` entry so the next cache
                // read hydrates the complete `LintRun` from disk instead of assuming a start.
                statuses.remove(&key);
            },
            LintStatus::NoLog => {
                statuses.insert(key, CachedLintStatus::NoLog);
            },
            LintStatus::Running(..) | LintStatus::Stale | LintStatus::Waiting => {},
        }
    }
    let _ = background_tx.send(BackgroundMsg::LintStatus {
        path: AbsolutePath::from(project_root),
        status,
        origin,
    });
}

/// Substitute the lint placeholder variables (`$NAME` and `${NAME}`) in
/// `command` with their resolved paths. Done in Rust rather than relying on
/// the shell so commands behave identically under `/bin/sh` and `cmd.exe`
/// (the latter does not expand `$NAME`). The matching variables are still set
/// on the child env below, so user-authored variables keep working through
/// whichever shell runs the command.
fn expand_lint_placeholders(
    command: &str,
    project_root: &Path,
    manifest_path: &Path,
    output_dir: &Path,
) -> String {
    let mut expanded = command.to_string();
    for (name, path) in [
        ("PROJECT_DIR", project_root),
        ("MANIFEST_PATH", manifest_path),
        ("LINT_OUTPUT_DIR", output_dir),
    ] {
        let value = path.to_string_lossy();
        expanded = expanded.replace(&format!("${{{name}}}"), value.as_ref());
        expanded = expanded.replace(&format!("${name}"), value.as_ref());
    }
    expanded
}

/// Probe whether direnv can load the project's environment.
///
/// A blocked `.envrc`, failed flake evaluation, missing input, or missing direnv can stop the
/// shell. A failed shell exit can look like a Clippy finding even though Cargo never ran.
/// Probe first to report the environment failure and skip the lint commands.
/// `run_command` gives the probe the same process group and pause handling as a lint command.
/// Its `direnv-latest.log` contains the error.
#[cfg(windows)]
fn env_probe(_: &CommandContext<'_>) -> io::Result<LintEnvironmentReadiness> {
    Ok(LintEnvironmentReadiness::Ready)
}

#[cfg(not(windows))]
fn env_probe(context: &CommandContext<'_>) -> io::Result<LintEnvironmentReadiness> {
    match shell_environment(context.project_root) {
        ShellEnvironment::Inherited => return Ok(LintEnvironmentReadiness::Ready),
        ShellEnvironment::Direnv => {},
    }
    let probe = LintCommandConfig {
        name:    ENV_PROBE_NAME.to_string(),
        command: ENV_PROBE_COMMAND.to_string(),
    };
    let execution = run_command(context, &probe, 0)?;
    Ok(match execution.outcome {
        CommandOutcome::Passed => LintEnvironmentReadiness::Ready,
        CommandOutcome::Failed | CommandOutcome::Deferred => {
            LintEnvironmentReadiness::Unavailable(execution)
        },
    })
}

/// Rewrite the run record for a project whose environment could not be loaded:
/// the probe first, carrying direnv's output in its log, then every configured
/// command marked `Skipped` — none of them ran, and none of them has a log from
/// this run to open.
#[cfg(not(windows))]
fn record_env_unavailable(run: &mut LintRun, project_root: &Path, execution: &CommandExecution) {
    for command in &mut run.commands {
        command.status = LintCommandStatus::Skipped;
        command.duration_ms = LintCommandDuration::NotRecorded;
        command.exit_code = LintCommandExitCode::NotRecorded;
    }
    run.commands.insert(
        0,
        LintCommand {
            name:        ENV_PROBE_NAME.to_string(),
            command:     shell_command_display(ENV_PROBE_COMMAND, project_root),
            status:      LintCommandStatus::Failed,
            duration_ms: LintCommandDuration::MeasuredMilliseconds(execution.duration_ms),
            exit_code:   execution.termination.recorded_exit_code(),
            log_file:    format!("{ENV_PROBE_NAME}-latest.log"),
        },
    );
}

/// Drains one of a command's output pipes, returning its bytes verbatim for the
/// log while reporting file-lock waits as they arrive. Reading a line at a time
/// rather than to EOF is what makes a wait observable while the command is
/// still running; the accumulated bytes are the same either way.
fn scan_stream<R: Read>(
    source: Option<R>,
    stream: OutputStream,
    reporter: &PhaseReporter,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    let Some(source) = source else {
        return bytes;
    };
    let mut reader = BufReader::new(source);
    loop {
        let line_start = bytes.len();
        match reader.read_until(b'\n', &mut bytes) {
            Ok(0) | Err(_) => return bytes,
            Ok(_) => {},
        }
        let line = String::from_utf8_lossy(&bytes[line_start..]);
        // Cargo emits no acquisition notice, so `line` without
        // `FILE_LOCK_WAIT_MARKER` sets this `OutputStream` to
        // `LintRunPhase::Executing`.
        let phase = if line.contains(FILE_LOCK_WAIT_MARKER) {
            LintRunPhase::Blocked
        } else {
            LintRunPhase::Executing
        };
        reporter.record(stream, phase);
    }
}

fn run_command(
    context: &CommandContext<'_>,
    command: &LintCommandConfig,
    index: usize,
) -> io::Result<CommandExecution> {
    let project_root = context.project_root;
    let output_dir = context.output_dir;
    let child_slot = context.child_slot;
    let log_name = command_log_name(CommandLabel::from(command.name.as_str()), index);
    let log_path = output_dir.join(format!("{log_name}-latest.log"));
    let tmp_path = output_dir.join(format!("{log_name}-latest.log.tmp"));

    let started = Instant::now();
    let expanded = expand_lint_placeholders(
        &command.command,
        project_root,
        context.manifest_path,
        output_dir,
    );
    let mut shell = build_shell_command(&expanded, shell_environment(project_root), project_root);
    shell
        .current_dir(project_root)
        .env("PROJECT_DIR", project_root)
        .env("MANIFEST_PATH", context.manifest_path)
        .env("LINT_OUTPUT_DIR", output_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // `isolate_process_group` lets pause handling stop the shell and its descendants.
    // `Child::kill` alone would leave the lint descendants running.
    isolate_process_group(&mut shell);
    let spawn_result = shell.spawn();

    let (outcome, termination, bytes) = match spawn_result {
        Ok(mut child) => {
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            if let Ok(mut slot) = child_slot.lock() {
                *slot = LintChildOwnership::Running(child);
            }
            let stdout_reporter = context.reporter.clone();
            let stdout_join =
                thread::spawn(move || scan_stream(stdout, OutputStream::Stdout, &stdout_reporter));
            let stderr_reporter = context.reporter.clone();
            let stderr_join =
                thread::spawn(move || scan_stream(stderr, OutputStream::Stderr, &stderr_reporter));
            let mut bytes = stdout_join.join().unwrap_or_default();
            bytes.extend(stderr_join.join().unwrap_or_default());
            // `stdout_join` and `stderr_join` have reached EOF;
            // `context.reporter.clear()` removes any final
            // `FILE_LOCK_WAIT_MARKER` state so `LintRunPhase::Blocked` cannot
            // outlive the command.
            context.reporter.clear();
            let taken = child_slot
                .lock()
                .map_or(LintChildOwnership::Idle, |mut slot| {
                    std::mem::replace(&mut *slot, LintChildOwnership::Idle)
                });
            match taken {
                LintChildOwnership::Running(mut child) => match child.wait() {
                    Ok(status) => (
                        CommandOutcome::from(status),
                        status.code().map_or(
                            CommandTermination::TerminatedWithoutCode,
                            CommandTermination::Exited,
                        ),
                        bytes,
                    ),
                    Err(err) => (
                        CommandOutcome::Failed,
                        CommandTermination::WaitFailed,
                        format!(
                            "failed to await lint command '{}': {err}\n",
                            command.command
                        )
                        .into_bytes(),
                    ),
                },
                LintChildOwnership::Idle => (
                    CommandOutcome::Failed,
                    CommandTermination::ChildUnavailable,
                    bytes,
                ),
            }
        },
        Err(err) => (
            CommandOutcome::Failed,
            CommandTermination::SpawnFailed,
            format!(
                "failed to spawn lint command '{}': {err}\n",
                command.command
            )
            .into_bytes(),
        ),
    };

    let old_size = tui_pane::file_size_or_zero(&log_path);
    std::fs::write(&tmp_path, bytes)?;
    std::fs::rename(tmp_path, &log_path)?;
    let new_size = tui_pane::file_size_or_zero(&log_path);
    cache_size_index::apply_write_delta(context.cache_root, old_size, new_size);
    Ok(CommandExecution {
        outcome,
        termination,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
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

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::Mutex;

    use tempfile::TempDir;

    use super::*;
    use crate::channel;
    use crate::channel::Receiver;
    use crate::config::CargoPortConfig;
    use crate::config::LintCommandConfig;

    #[test]
    fn writes_reports_under_configured_cache_root() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");

        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        let commands = vec![LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];

        let (tx, _rx) = channel::unbounded();
        let pause_state = PauseState::default();
        run_commands_for_project(
            project_dir.path(),
            "~/rust/demo",
            &RunCommandsConfig {
                cache_root:      cache_root.as_path(),
                commands:        &commands,
                cache_retention: CacheRetentionPolicy::Unlimited,
                pause_state:     &pause_state,
            },
            &Arc::new(Mutex::new(HashMap::new())),
            &tx,
            &Arc::new(Mutex::new(LintChildOwnership::Idle)),
            LintRunOrigin::Normal,
        )
        .expect("run commands");

        let report_dir = paths::output_dir_under(&cache_root, project_dir.path());
        let latest_path = paths::latest_path_under(&cache_root, project_dir.path());
        let history_path = paths::history_path_under(&cache_root, project_dir.path());
        let report = std::fs::read_to_string(report_dir.join("echo-latest.log"))
            .expect("read command report");
        let latest = std::fs::read_to_string(latest_path).expect("read latest report");
        let history = std::fs::read_to_string(history_path).expect("read history report");

        // `cmd`'s `echo` emits `\r\n`; `report.replace` normalizes them so the check is
        // host-agnostic.
        assert_eq!(report.replace("\r\n", "\n"), "lint ok\n");
        assert!(latest.contains("\"status\": \"passed\""));
        assert!(history.contains("\"status\":\"passed\""));
    }

    /// A project with a manifest, plus a temp cache root to lint it under.
    fn deferral_fixture() -> (TempDir, TempDir, AbsolutePath) {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        (cache_dir, project_dir, cache_root)
    }

    #[derive(Debug, PartialEq)]
    enum LastPublishedLintStatus {
        NoPublication,
        Published(LintStatus),
    }

    /// Run `commands` once and return the attempt with the last status it
    /// published.
    fn run_once(
        project_root: &Path,
        cache_root: &Path,
        commands: &[LintCommandConfig],
    ) -> (RunAttempt, LastPublishedLintStatus) {
        let (tx, rx) = channel::unbounded();
        let pause_state = PauseState::default();
        let run_attempt = run_commands_for_project(
            project_root,
            "~/rust/demo",
            &RunCommandsConfig {
                cache_root,
                commands,
                cache_retention: CacheRetentionPolicy::Unlimited,
                pause_state: &pause_state,
            },
            &Arc::new(Mutex::new(HashMap::new())),
            &tx,
            &Arc::new(Mutex::new(LintChildOwnership::Idle)),
            LintRunOrigin::Normal,
        )
        .expect("run commands");
        let last_status = rx
            .try_iter()
            .filter_map(|msg| match msg {
                BackgroundMsg::LintStatus { status, .. } => Some(status),
                _ => None,
            })
            .last()
            .map_or(
                LastPublishedLintStatus::NoPublication,
                LastPublishedLintStatus::Published,
            );
        (run_attempt, last_status)
    }

    fn deferring_command(name: &str) -> LintCommandConfig {
        LintCommandConfig {
            name:    name.to_string(),
            command: format!("exit {DEFER_EXIT_CODE}"),
        }
    }

    #[test]
    fn exit_75_keeps_the_prior_latest_and_writes_no_history() {
        let (_cache_dir, project_dir, cache_root) = deferral_fixture();
        let echo = LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        };
        let (first_attempt, _) = run_once(project_dir.path(), &cache_root, &[echo]);
        assert_eq!(first_attempt, RunAttempt::Ended);
        let latest_path = paths::latest_path_under(&cache_root, project_dir.path());
        let history_path = paths::history_path_under(&cache_root, project_dir.path());
        let prior_latest = std::fs::read(&latest_path).expect("read prior latest");
        let prior_history = std::fs::read(&history_path).expect("read prior history");

        let (run_attempt, last_status) = run_once(
            project_dir.path(),
            &cache_root,
            &[deferring_command("policy")],
        );

        assert_eq!(run_attempt, RunAttempt::Deferred);
        assert_eq!(
            last_status,
            LastPublishedLintStatus::Published(LintStatus::Waiting)
        );
        assert_eq!(
            std::fs::read(&latest_path).expect("read latest"),
            prior_latest,
            "a deferral puts the prior latest.json back byte for byte"
        );
        assert_eq!(
            std::fs::read(&history_path).expect("read history"),
            prior_history,
            "a deferral writes no history entry"
        );
    }

    #[test]
    fn commands_after_a_deferral_do_not_run() {
        let (_cache_dir, project_dir, cache_root) = deferral_fixture();
        let after = LintCommandConfig {
            name:    "after".to_string(),
            command: "echo after".to_string(),
        };

        let (run_attempt, _) = run_once(
            project_dir.path(),
            &cache_root,
            &[deferring_command("policy"), after],
        );

        assert_eq!(run_attempt, RunAttempt::Deferred);
        let output_dir = paths::output_dir_under(&cache_root, project_dir.path());
        assert!(output_dir.join("policy-latest.log").exists());
        assert!(
            !output_dir.join("after-latest.log").exists(),
            "the command after a deferral must not run"
        );
        assert!(
            !paths::latest_path_under(&cache_root, project_dir.path()).exists(),
            "a deferral with no prior latest.json leaves none"
        );
    }

    fn phase_reporter(background_tx: &Sender<BackgroundMsg>) -> PhaseReporter {
        PhaseReporter {
            project_root:  AbsolutePath::from(Path::new("/abs/demo")),
            started_at:    Local::now().fixed_offset(),
            origin:        LintRunOrigin::Normal,
            background_tx: background_tx.clone(),
            phase:         LintPipeWaitState::default(),
        }
    }

    /// Drain every `Running` phase published so far, in order.
    fn published_phases(background_rx: &Receiver<BackgroundMsg>) -> Vec<LintRunPhase> {
        let mut phases = Vec::new();
        while let Ok(msg) = background_rx.try_recv() {
            if let BackgroundMsg::LintStatus {
                status: LintStatus::Running(_, phase),
                ..
            } = msg
            {
                phases.push(phase);
            }
        }
        phases
    }

    #[test]
    fn scanning_output_reports_file_lock_waits_and_passes_log_bytes_through() {
        // `raw` contains Cargo's ANSI-wrapped `FILE_LOCK_WAIT_MARKER` and a
        // subsequent Checking line: acquisition emits no notice, so
        // `scan_stream` must detect recovery from later progress.
        let raw = concat!(
            "    Compiling demo v0.1.0\n",
            "\u{1b}[1m\u{1b}[92m    Blocking\u{1b}[0m waiting for file lock on build directory\n",
            "    Checking demo v0.1.0\n",
        );
        let (background_tx, background_rx) = channel::unbounded();
        let reporter = phase_reporter(&background_tx);

        let bytes = scan_stream(
            Some(io::Cursor::new(raw.as_bytes())),
            OutputStream::Stderr,
            &reporter,
        );

        assert_eq!(
            bytes,
            raw.as_bytes(),
            "log bytes must pass through verbatim"
        );
        assert_eq!(
            published_phases(&background_rx),
            vec![LintRunPhase::Blocked, LintRunPhase::Executing]
        );
    }

    #[test]
    fn a_wait_on_one_stream_is_not_cleared_by_output_on_the_other() {
        let (background_tx, background_rx) = channel::unbounded();
        let reporter = phase_reporter(&background_tx);

        reporter.record(OutputStream::Stderr, LintRunPhase::Blocked);
        reporter.record(OutputStream::Stdout, LintRunPhase::Executing);
        assert_eq!(
            published_phases(&background_rx),
            vec![LintRunPhase::Blocked],
            "stdout progress must not clear a wait still held on stderr"
        );

        reporter.record(OutputStream::Stderr, LintRunPhase::Executing);
        assert_eq!(
            published_phases(&background_rx),
            vec![LintRunPhase::Executing]
        );
    }

    #[test]
    fn ending_a_command_clears_a_wait_it_never_recovered_from() {
        let (background_tx, background_rx) = channel::unbounded();
        let reporter = phase_reporter(&background_tx);

        reporter.record(OutputStream::Stderr, LintRunPhase::Blocked);
        reporter.clear();

        assert_eq!(
            published_phases(&background_rx),
            vec![LintRunPhase::Blocked, LintRunPhase::Executing]
        );
    }

    #[test]
    fn a_running_command_publishes_its_file_lock_wait() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");

        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        let commands = vec![LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo Blocking waiting for file lock on build directory && echo Checking demo"
                .to_string(),
        }];

        let (background_tx, background_rx) = channel::unbounded();
        let pause_state = PauseState::default();
        run_commands_for_project(
            project_dir.path(),
            "~/rust/demo",
            &RunCommandsConfig {
                cache_root:      cache_root.as_path(),
                commands:        &commands,
                cache_retention: CacheRetentionPolicy::Unlimited,
                pause_state:     &pause_state,
            },
            &Arc::new(Mutex::new(HashMap::new())),
            &background_tx,
            &Arc::new(Mutex::new(LintChildOwnership::Idle)),
            LintRunOrigin::Normal,
        )
        .expect("run commands");

        assert!(
            published_phases(&background_rx).contains(&LintRunPhase::Blocked),
            "the wait notice on the command's output should reach the UI"
        );
    }

    /// An `.envrc` that direnv cannot load, whichever way direnv is set up
    /// here: a fresh temp directory is never in direnv's allowlist, and the
    /// `exit 1` fails the load even if it somehow were. If direnv is not
    /// installed at all the probe fails at spawn, which is the same condition.
    #[cfg(not(windows))]
    fn write_unloadable_envrc(project_dir: &Path) {
        std::fs::write(project_dir.join(ENVRC), "exit 1\n").expect("write .envrc");
    }

    #[cfg(not(windows))]
    #[test]
    fn unloadable_env_reports_env_unavailable_and_runs_no_lint() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        write_unloadable_envrc(project_dir.path());

        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        let commands = vec![LintCommandConfig {
            name:    "clippy".to_string(),
            command: "touch ran.txt".to_string(),
        }];

        let (tx, _rx) = channel::unbounded();
        let pause_state = PauseState::default();
        run_commands_for_project(
            project_dir.path(),
            "~/rust/demo",
            &RunCommandsConfig {
                cache_root:      cache_root.as_path(),
                commands:        &commands,
                cache_retention: CacheRetentionPolicy::Unlimited,
                pause_state:     &pause_state,
            },
            &Arc::new(Mutex::new(HashMap::new())),
            &tx,
            &Arc::new(Mutex::new(LintChildOwnership::Idle)),
            LintRunOrigin::Normal,
        )
        .expect("run commands");

        assert!(
            !project_dir.path().join("ran.txt").exists(),
            "no lint command may run once the environment probe fails"
        );

        let run = match artifacts::read_latest_file(&paths::latest_path_under(
            &cache_root,
            project_dir.path(),
        )) {
            LatestLintRecord::Readable(run) => Some(run),
            LatestLintRecord::Unavailable => None,
        }
        .expect("read latest");
        assert_eq!(run.status, LintRunStatus::EnvUnavailable);
        assert!(
            matches!(status::parse_run(&run), LintStatus::EnvUnavailable(_)),
            "the project status must not read as a lint failure"
        );

        let probe = run.commands.first().expect("probe entry");
        assert_eq!(probe.name, ENV_PROBE_NAME);
        assert_eq!(probe.status, LintCommandStatus::Failed);
        assert!(
            probe.command.starts_with("direnv exec "),
            "the record should name the line that ran: {}",
            probe.command
        );
        assert_eq!(run.commands[1].name, "clippy");
        assert_eq!(run.commands[1].status, LintCommandStatus::Skipped);
        assert_eq!(
            run.commands[1].duration_ms,
            LintCommandDuration::NotRecorded
        );
        assert_eq!(run.commands[1].exit_code, LintCommandExitCode::NotRecorded);

        let probe_log =
            paths::output_dir_under(&cache_root, project_dir.path()).join(&probe.log_file);
        assert!(
            probe_log.exists(),
            "direnv's own error must be readable from the run"
        );
    }

    #[test]
    fn skips_non_projects_before_writing_status() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        let commands = vec![LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];

        let (tx, _rx) = channel::unbounded();
        let pause_state = PauseState::default();
        run_commands_for_project(
            project_dir.path(),
            "~/rust/demo",
            &RunCommandsConfig {
                cache_root:      cache_dir.path(),
                commands:        &commands,
                cache_retention: CacheRetentionPolicy::Unlimited,
                pause_state:     &pause_state,
            },
            &Arc::new(Mutex::new(HashMap::new())),
            &tx,
            &Arc::new(Mutex::new(LintChildOwnership::Idle)),
            LintRunOrigin::Normal,
        )
        .expect("run commands");

        let latest_path = paths::latest_path_under(cache_dir.path(), project_dir.path());
        let history_path = paths::history_path_under(cache_dir.path(), project_dir.path());
        assert!(!latest_path.exists());
        assert!(!history_path.exists());
    }

    #[test]
    fn finalize_guard_publishes_terminal_status_for_stranded_running_marker() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let run = build_pending_run(&[], Local::now().to_rfc3339());
        write_latest_under(cache_dir.path(), project_dir.path(), &run)
            .expect("write running latest");
        let status_cache = Arc::new(Mutex::new(HashMap::new()));
        let (background_tx, background_rx) = channel::unbounded();

        {
            let _guard = RunFinalizeGuard {
                cache_root:    cache_dir.path(),
                project_root:  project_dir.path(),
                status_cache:  &status_cache,
                background_tx: &background_tx,
                origin:        LintRunOrigin::CatchUp,
            };
        }

        assert!(matches!(
            background_rx.try_recv(),
            Ok(BackgroundMsg::LintStatus {
                status: LintStatus::NoLog,
                origin: LintRunOrigin::CatchUp,
                ..
            })
        ));
        assert!(matches!(
            read_status_from_disk(cache_dir.path(), project_dir.path()),
            CachedLintStatus::NoLog
        ));
    }

    #[test]
    fn finalize_guard_leaves_completed_marker() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        let completed = LintRun {
            run_id:        "completed".to_string(),
            started_at:    "2026-04-01T18:00:00-04:00".to_string(),
            finished_at:   LintRunFinishTime::Recorded("2026-04-01T18:00:10-04:00".to_string()),
            duration_ms:   LintRunDuration::MeasuredMilliseconds(10_000),
            status:        LintRunStatus::Passed,
            commands:      Vec::new(),
            archive_bytes: 0,
        };
        write_latest_under(cache_dir.path(), project_dir.path(), &completed).expect("write passed");
        let status_cache = Arc::new(Mutex::new(HashMap::new()));
        let (background_tx, _background_rx) = channel::unbounded();

        {
            let _guard = RunFinalizeGuard {
                cache_root:    cache_dir.path(),
                project_root:  project_dir.path(),
                status_cache:  &status_cache,
                background_tx: &background_tx,
                origin:        LintRunOrigin::Normal,
            };
        }

        assert!(paths::latest_path_under(cache_dir.path(), project_dir.path()).exists());
    }

    #[test]
    fn clear_latest_if_running_removes_running_latest() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        let running = LintRun {
            run_id:        "run-1".to_string(),
            started_at:    chrono::Utc::now().format("%+").to_string(),
            finished_at:   LintRunFinishTime::NotRecorded,
            duration_ms:   LintRunDuration::MeasuredMilliseconds(17_000),
            status:        LintRunStatus::Running,
            commands:      Vec::new(),
            archive_bytes: 0,
        };
        write_latest_under(cache_dir.path(), project_dir.path(), &running).expect("write latest");

        let cleanup =
            clear_latest_if_running_under(cache_dir.path(), project_dir.path()).expect("clear");

        assert!(matches!(cleanup, LatestRunCleanup::Cleared));
        assert!(!paths::latest_path_under(cache_dir.path(), project_dir.path()).exists());
    }
}
