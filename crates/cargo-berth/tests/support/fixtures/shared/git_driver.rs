//! Git commands for unit and integration tests.

use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::Path;
use std::process::Output;

use super::constants::CLAUDE_CODE_SESSION_ENVIRONMENT;
use super::constants::GIT_NO_OPTIONAL_LOCKS_ARG;
use super::constants::SESSION_ENVIRONMENT;
use crate::fixtures::FixtureCommand as Command;
use crate::git::CommandDeadlineExt as _;

/// Names a specific `cargo-berth` for a managed hook, ahead of the installed one.
pub const EXECUTABLE_ENVIRONMENT: &str = "CARGO_BERTH_EXECUTABLE";

/// Points git's hook lookup at a path that holds no hook on any platform.
const HOOKS_DISABLED_CONFIGURATION: &str = "core.hooksPath=/dev/null";

/// Git configuration inherited by every git process a test starts.
const AUTO_MAINTENANCE_DISABLED_CONFIGURATION: [(&str, &str); 2] =
    [("maintenance.auto", "false"), ("gc.auto", "0")];

/// Variables that pass the test runner's Berth identity or bypass to a fixture.
pub(super) const BERTH_COORDINATION_ENVIRONMENT: [&str; 3] =
    [SESSION_ENVIRONMENT, "CARGO_BERTH_RUN", "CARGO_BERTH_BYPASS"];

/// Keep git from leaving background maintenance in a test repository.
pub(super) fn disable_git_auto_maintenance(command: &mut Command) {
    command.env(
        "GIT_CONFIG_COUNT",
        AUTO_MAINTENANCE_DISABLED_CONFIGURATION.len().to_string(),
    );
    for (index, (key, value)) in AUTO_MAINTENANCE_DISABLED_CONFIGURATION.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
}

/// Start Git with the fixture repository's settings and no global or system settings.
#[must_use]
pub fn fixture_git_command() -> Command { fixture_git_command_with_program("git") }

/// The restore test needs the absolute Git path because it clears PATH.
pub(crate) fn fixture_git_command_with_program(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    disable_git_auto_maintenance(&mut command);
    command
}

/// Start a git command whose managed hooks run the `cargo-berth` under test.
///
/// A managed hook resolves `cargo-berth` when it runs, and an installed copy
/// answers that resolution first. Every git command a test issues can fire a
/// hook, so each one names the built binary and the environment carries it
/// through git into the hook. Without this a test proves nothing about the code
/// it was compiled from: it reports on whatever `cargo install` last left behind.
///
/// The hook's `cargo-berth` would read this process's Claude Code session as its
/// harness session, so the command clears `CLAUDE_CODE_SESSION_ENVIRONMENT`.
///
/// Porcelain git can start detached `git maintenance` that outlives the command.
/// On git 2.55, its child can still hold `.git/objects/maintenance.lock` after
/// `git commit` returns, then delete it while a `RepositoryTemplate` copy reads
/// that file. A geometric repack can also delete a pack another commit is
/// reading. Every git a test starts therefore disables auto maintenance; hooks
/// and `cargo-berth` inherit the setting.
///
/// `executable` is the test crate's own `env!("CARGO_BIN_EXE_cargo-berth")`,
/// which only that crate can expand.
#[must_use]
pub fn git_command(executable: &str) -> Command {
    let mut command = fixture_git_command();
    command
        .env(EXECUTABLE_ENVIRONMENT, executable)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT);
    command
}

/// Whether git may take the optional locks it caches its own work under.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum OptionalLocks {
    /// Let git take them, as an ordinary working checkout does.
    Taken,
    /// Refuse them, so reading a repository never writes to it.
    Refused,
}

/// How one test file drives git against the repository its fixtures build.
#[derive(Clone, Copy)]
pub struct GitDriver {
    /// The `cargo-berth` a managed hook must run, from the test crate's own
    /// `env!("CARGO_BIN_EXE_cargo-berth")`.
    pub executable:          &'static str,
    /// Whether git may take the locks it would otherwise write while reading.
    pub optional_locks:      OptionalLocks,
    /// Additional variables to clear before Git starts.
    pub cleared_environment: &'static [&'static str],
}

impl GitDriver {
    /// Run git and assert it succeeded.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started or reports failure.
    pub fn run<Arguments, Argument>(self, repository_root: &Path, arguments: Arguments)
    where
        Arguments: IntoIterator<Item = Argument>,
        Argument: AsRef<OsStr>,
    {
        let (mut command, arguments) = self.prepare(repository_root, arguments);
        let output = capture(&mut command);
        assert_success(&output, &arguments);
    }

    /// Run git without running any hook, and assert it succeeded.
    ///
    /// Only for a fixture step whose hooked form changes no `cargo-berth` state, as
    /// a gate test proves for each kind: a configuration commit on a trunk with no
    /// reservation
    /// (`hooked_configuration_commit_on_an_unreserved_trunk_leaves_berth_state_unchanged`), and
    /// a switch to a new or existing branch
    /// (`hooked_branch_switches_of_the_recovery_fixture_leave_berth_state_unchanged`).
    /// Any other setup commit keeps its hooks: the post-commit drift check records it,
    /// even with no reservation in the ledger.
    ///
    /// A test can also call this function for a Git step that `cargo-berth` must not see.
    /// The test then checks how a later command finds that step.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started or reports failure.
    pub fn run_without_hooks<Arguments, Argument>(
        self,
        repository_root: &Path,
        arguments: Arguments,
    ) where
        Arguments: IntoIterator<Item = Argument>,
        Argument: AsRef<OsStr>,
    {
        self.run(repository_root, arguments_without_hooks(arguments));
    }

    /// Add a linked worktree at `worktree_root` on a new `branch` started from
    /// `start_point`, without running any hook.
    ///
    /// A hooked add starts `cargo-berth` from the `reference-transaction` hook for
    /// the new branch, about 90 processes in all. For a branch that is neither the
    /// trunk nor a listed gate target, with no apply rebase stopped in
    /// `repository_root`, that run changes nothing in the repository, as the gate
    /// test `hooked_worktree_add_of_a_new_branch_leaves_the_repository_unchanged`
    /// proves. A fixture add under those conditions skips the hook and starts
    /// only git.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started or reports failure.
    pub fn add_worktree_without_hooks(
        self,
        repository_root: &Path,
        worktree_root: &Path,
        branch: &str,
        start_point: &str,
    ) {
        self.run_without_hooks(
            repository_root,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--quiet"),
                OsStr::new("-b"),
                OsStr::new(branch),
                worktree_root.as_os_str(),
                OsStr::new(start_point),
            ],
        );
    }

    /// Build the command this policy describes, and its arguments for diagnostics.
    pub(in super::super) fn prepare<Arguments, Argument>(
        self,
        repository_root: &Path,
        arguments: Arguments,
    ) -> (Command, Vec<OsString>)
    where
        Arguments: IntoIterator<Item = Argument>,
        Argument: AsRef<OsStr>,
    {
        let arguments: Vec<OsString> = arguments
            .into_iter()
            .map(|argument| argument.as_ref().to_owned())
            .collect();
        let mut command = git_command(self.executable);
        if self.optional_locks == OptionalLocks::Refused {
            command.arg(GIT_NO_OPTIONAL_LOCKS_ARG);
        }
        command.args(&arguments).current_dir(repository_root);
        for name in BERTH_COORDINATION_ENVIRONMENT
            .into_iter()
            .chain(self.cleared_environment.iter().copied())
        {
            command.env_remove(name);
        }
        (command, arguments)
    }
}

/// Put the `HOOKS_DISABLED_CONFIGURATION` option before `arguments`.
pub(in super::super) fn arguments_without_hooks<Arguments, Argument>(
    arguments: Arguments,
) -> impl Iterator<Item = OsString>
where
    Arguments: IntoIterator<Item = Argument>,
    Argument: AsRef<OsStr>,
{
    [OsStr::new("-c"), OsStr::new(HOOKS_DISABLED_CONFIGURATION)]
        .map(OsStr::to_owned)
        .into_iter()
        .chain(
            arguments
                .into_iter()
                .map(|argument| argument.as_ref().to_owned()),
        )
}

pub(in super::super) fn capture(command: &mut Command) -> Output {
    command.bounded_output().expect("git should run")
}

pub(in super::super) fn assert_success(output: &Output, arguments: &[OsString]) {
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
