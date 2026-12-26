//! Git invocation shared by the `cargo-berth` integration tests.
//!
//! Each test file selects the optional lock policy and any additional variables to clear.

mod history;

use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Output;

pub use history::remove_loose_object;

use crate::CommandDeadlineExt as _;
use crate::FixtureCommand as Command;
use crate::constants::CLAUDE_CODE_SESSION_ENVIRONMENT;
use crate::constants::GIT_NO_OPTIONAL_LOCKS_ARG;
use crate::constants::SESSION_ENVIRONMENT;

/// Names a specific `cargo-berth` for a managed hook, ahead of the installed one.
pub const EXECUTABLE_ENVIRONMENT: &str = "CARGO_BERTH_EXECUTABLE";

/// Points git's hook lookup at a path that holds no hook on any platform.
const HOOKS_DISABLED_CONFIGURATION: &str = "core.hooksPath=/dev/null";

/// Git configuration inherited by every git process a test starts.
const AUTO_MAINTENANCE_DISABLED_CONFIGURATION: [(&str, &str); 2] =
    [("maintenance.auto", "false"), ("gc.auto", "0")];

/// Variables that pass the test runner's Berth identity or bypass to a fixture.
pub(crate) const BERTH_COORDINATION_ENVIRONMENT: [&str; 3] =
    [SESSION_ENVIRONMENT, "CARGO_BERTH_RUN", "CARGO_BERTH_BYPASS"];

/// Keep git from leaving background maintenance in a test repository.
pub(crate) fn disable_git_auto_maintenance(command: &mut Command) {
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

    /// Run git, assert it succeeded, and return its trimmed standard output.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started, reports failure, or writes output
    /// that is not UTF-8.
    #[must_use]
    pub fn stdout<Arguments, Argument>(self, repository_root: &Path, arguments: Arguments) -> String
    where
        Arguments: IntoIterator<Item = Argument>,
        Argument: AsRef<OsStr>,
    {
        let (mut command, arguments) = self.prepare(repository_root, arguments);
        if let FixtureReferenceRead::Resolved(object) =
            fixture_reference_read(repository_root, &arguments)
        {
            return object;
        }
        let output = capture(&mut command);
        assert_success(&output, &arguments);
        String::from_utf8(output.stdout)
            .expect("git output should be UTF-8")
            .trim()
            .to_owned()
    }

    /// Run git and return its captured result, whether it succeeded or not.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started.
    #[must_use]
    pub fn output<Arguments, Argument>(self, repository_root: &Path, arguments: Arguments) -> Output
    where
        Arguments: IntoIterator<Item = Argument>,
        Argument: AsRef<OsStr>,
    {
        let (mut command, _) = self.prepare(repository_root, arguments);
        capture(&mut command)
    }

    /// Run git with one variable set, overriding whatever this policy clears.
    ///
    /// The variable is applied after the policy's clears, so a test can hand a
    /// hook exactly the value the policy exists to keep out of it.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started.
    #[must_use]
    pub fn output_with_environment(
        self,
        repository_root: &Path,
        arguments: &[&str],
        name: &str,
        value: &str,
    ) -> Output {
        let (mut command, _) = self.prepare(repository_root, arguments);
        command.env(name, value);
        capture(&mut command)
    }

    /// Run git without capturing its streams and report whether it succeeded.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started.
    #[must_use]
    pub fn succeeds(self, repository_root: &Path, arguments: &[&str]) -> bool {
        let (mut command, _) = self.prepare(repository_root, arguments);
        command.bounded_status().expect("git should run").success()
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

    /// Run git without running any hook, and return its captured result, whether it succeeded or
    /// not.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started.
    #[must_use]
    pub fn output_without_hooks<Arguments, Argument>(
        self,
        repository_root: &Path,
        arguments: Arguments,
    ) -> Output
    where
        Arguments: IntoIterator<Item = Argument>,
        Argument: AsRef<OsStr>,
    {
        self.output(repository_root, arguments_without_hooks(arguments))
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
    fn prepare<Arguments, Argument>(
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
fn arguments_without_hooks<Arguments, Argument>(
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

/// A known fixture reference can be read directly; every other expression stays Git's job.
enum FixtureReferenceRead {
    Resolved(String),
    UseGit,
}

fn fixture_reference_read(root: &Path, arguments: &[OsString]) -> FixtureReferenceRead {
    let [command, reference] = arguments else {
        return FixtureReferenceRead::UseGit;
    };
    if command != "rev-parse" {
        return FixtureReferenceRead::UseGit;
    }
    let Some(reference) = reference.to_str() else {
        return FixtureReferenceRead::UseGit;
    };
    // These fixture branches are created explicitly. Revision expressions, options and
    // ambiguous short names must still be interpreted by Git.
    let reference = match reference {
        "HEAD" => "HEAD",
        "main" | "refs/heads/main" => "refs/heads/main",
        "integration" | "refs/heads/integration" => "refs/heads/integration",
        _ => return FixtureReferenceRead::UseGit,
    };
    read_fixture_reference(root, reference)
        .map_or(FixtureReferenceRead::UseGit, FixtureReferenceRead::Resolved)
}

/// The optional result is a filesystem fast-path boundary, never a missing-ref verdict.
fn read_fixture_reference(root: &Path, reference: &str) -> Option<String> {
    let git = root.join(".git");
    let administration = if git.is_dir() {
        git
    } else {
        let pointer = fs::read_to_string(git).ok()?;
        root.join(pointer.trim().strip_prefix("gitdir: ")?)
    };
    let common = match fs::read_to_string(administration.join("commondir")) {
        Ok(relative) => administration.join(relative.trim()),
        Err(error) if error.kind() == ErrorKind::NotFound => administration.clone(),
        Err(_) => return None,
    };
    let mut reference = reference.to_owned();
    for _ in 0..8 {
        let directory = if reference == "HEAD" {
            &administration
        } else {
            &common
        };
        match fs::read_to_string(directory.join(&reference)) {
            Ok(value) => {
                let value = value.trim();
                if let Some(target) = value.strip_prefix("ref: ") {
                    if !target.starts_with("refs/") || target.split('/').any(|part| part == "..") {
                        return None;
                    }
                    target.clone_into(&mut reference);
                } else {
                    return fixture_object_name(value);
                }
            },
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let packed = fs::read_to_string(common.join("packed-refs")).ok()?;
                for line in packed.lines() {
                    if let Some((object, name)) = line.split_once(' ')
                        && name == reference
                    {
                        return fixture_object_name(object);
                    }
                }
                return None;
            },
            Err(_) => return None,
        }
    }
    None
}

fn fixture_object_name(value: &str) -> Option<String> {
    (matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_owned())
}

fn capture(command: &mut Command) -> Output { command.bounded_output().expect("git should run") }

fn assert_success(output: &Output, arguments: &[OsString]) {
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::fixture_git_command;
    use crate::CommandDeadlineExt as _;
    use crate::FixtureCommand as Command;

    #[test]
    fn fixture_reference_reads_need_no_git_for_loose_packed_and_linked_heads() {
        const PROBE: &str = "CARGO_BERTH_FIXTURE_REF_PROBE";
        if let Some(root) = std::env::var_os(PROBE) {
            let driver = super::GitDriver {
                executable:          "unused-berth",
                optional_locks:      super::OptionalLocks::Taken,
                cleared_environment: &[],
            };
            let root = std::path::Path::new(&root);
            let main = std::env::var("CARGO_BERTH_FIXTURE_MAIN").expect("expected main");
            let integration =
                std::env::var("CARGO_BERTH_FIXTURE_INTEGRATION").expect("expected integration");
            assert_eq!(driver.stdout(root, ["rev-parse", "HEAD"]), main);
            assert_eq!(driver.stdout(root, ["rev-parse", "main"]), main);
            assert_eq!(
                driver.stdout(root, ["rev-parse", "integration"]),
                integration
            );
            assert_eq!(
                driver.stdout(&root.join("linked"), ["rev-parse", "HEAD"]),
                integration
            );
            assert_eq!(
                driver.stdout(&root.join("linked"), ["rev-parse", "main"]),
                main
            );
            return;
        }
        let repository = tempdir().expect("fixture should exist");
        let root = repository.path();
        let run = |arguments: &[&str]| {
            let output = fixture_git_command()
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(arguments)
                .current_dir(root)
                .bounded_output()
                .expect("fixture Git should run");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout)
                .expect("Git output should be UTF-8")
                .trim()
                .to_owned()
        };
        run(&["init", "--quiet", "--initial-branch=main"]);
        run(&["commit", "--quiet", "--allow-empty", "-m", "base"]);
        let integration = run(&["rev-parse", "HEAD"]);
        run(&["branch", "integration"]);
        run(&["commit", "--quiet", "--allow-empty", "-m", "main"]);
        let main = run(&["rev-parse", "HEAD"]);
        run(&[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            "linked",
            "integration",
        ]);
        let empty_path = tempdir().expect("empty PATH should exist");
        let probe = || {
            let output = Command::new(std::env::current_exe().expect("test binary should resolve"))
                .args(["--exact", "git_driver::tests::fixture_reference_reads_need_no_git_for_loose_packed_and_linked_heads", "--nocapture"])
                .env(PROBE, root)
                .env("CARGO_BERTH_FIXTURE_MAIN", &main)
                .env("CARGO_BERTH_FIXTURE_INTEGRATION", &integration)
                .env("PATH", empty_path.path())
                .bounded_output()
                .expect("reference probe should run");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        probe();
        run(&["pack-refs", "--all", "--prune"]);
        probe();
        let driver = super::GitDriver {
            executable:          "unused-berth",
            optional_locks:      super::OptionalLocks::Refused,
            cleared_environment: &[],
        };
        assert_eq!(driver.stdout(root, ["rev-parse", "HEAD^{commit}"]), main);
    }

    #[test]
    fn commit_starts_no_background_maintenance() {
        let repository = tempdir().expect("temporary repository should exist");
        let trace = repository.path().join("git-trace2.log");

        let initialized = fixture_git_command()
            .args(["init", "--quiet"])
            .current_dir(repository.path())
            .bounded_status()
            .expect("git init should run");
        assert!(initialized.success(), "git init should succeed");

        let committed = fixture_git_command()
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "test commit",
            ])
            .env("GIT_TRACE2", &trace)
            .current_dir(repository.path())
            .bounded_status()
            .expect("git commit should run");
        assert!(committed.success(), "git commit should succeed");

        let trace = fs::read_to_string(trace).expect("git trace should read");
        assert!(
            !trace
                .lines()
                .any(|line| line.contains("child_start") && line.contains("maintenance")),
            "git commit started background maintenance:\n{trace}"
        );
    }
}
