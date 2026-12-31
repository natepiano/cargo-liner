mod ahead_behind;
mod branches;

use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;
use std::process::Output;

pub(crate) use ahead_behind::AheadBehind;
pub(crate) use ahead_behind::Comparison;
pub(super) use ahead_behind::parse_ahead_behind;
pub(super) use branches::AbbreviatedHeadProbe;
pub(crate) use branches::HeadBranch;
pub(crate) use branches::TrackedRef;
pub(super) use branches::get_current_branch;
pub(super) use branches::get_upstream_branch;
use tui_pane::DiskReadBytes;
use tui_pane::DiskReadMeasurement;
use tui_pane::PERF_LOG_TARGET;

#[cfg(test)]
pub(super) use self::tests::committed_repo;
#[cfg(test)]
pub(super) use self::tests::git_ceiling;
#[cfg(test)]
pub(super) use self::tests::run_git;
use super::constants::GIT_BINARY;
use super::constants::GIT_NO_OPTIONAL_LOCKS_ARG;

/// Standard output of a git command that exited 0.
#[derive(Debug)]
pub(in crate::project) struct GitStdout(String);

impl GitStdout {
    pub(super) fn nul_paths(&self) -> impl Iterator<Item = &Path> {
        self.0
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(Path::new)
    }

    pub(super) fn trimmed(&self) -> &str { self.0.trim() }
    pub(in crate::project) fn lines(&self) -> impl Iterator<Item = &str> { self.0.lines() }
}

#[derive(Debug)]
enum GitReadCause {
    /// The git process could not be started.
    NotStarted(ErrorKind),
    /// git exited with a status its caller does not read as an answer.
    Exited { code: i32, stderr: String },
    /// git was killed by a signal.
    Signalled,
    /// git exited 0, but its output did not parse.
    Unparsable,
}

/// Why git gave no answer. The runner logs it once at warn with its operation.
#[derive(Debug)]
pub(in crate::project) struct GitReadError {
    op:    String,
    cause: GitReadCause,
}

impl GitReadError {
    fn logged(op: &str, cause: GitReadCause) -> Self {
        let error = Self {
            op: op.to_string(),
            cause,
        };
        tracing::warn!(op, error = %error, "git read failed");
        error
    }

    pub(super) fn unparsable(op: &str) -> Self { Self::logged(op, GitReadCause::Unparsable) }
}

impl Display for GitReadError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: ", self.op)?;
        match &self.cause {
            GitReadCause::NotStarted(kind) => write!(formatter, "could not start git: {kind}"),
            GitReadCause::Exited { code, stderr } => {
                write!(formatter, "git exited {code}: {stderr}")
            },
            GitReadCause::Signalled => formatter.write_str("git was killed by a signal"),
            GitReadCause::Unparsable => formatter.write_str("git output did not parse"),
        }
    }
}

impl Error for GitReadError {}

/// A command whose documented exit 1 means "no".
#[derive(Debug)]
pub(in crate::project) enum GitAnswer {
    Yes(GitStdout),
    No,
}

/// Prevent read-only commands from refreshing the index and feeding the watcher.
fn git_command(repo_root: &Path) -> Command {
    let mut command = Command::new(GIT_BINARY);
    command
        .arg(GIT_NO_OPTIONAL_LOCKS_ARG)
        .current_dir(repo_root);
    #[cfg(test)]
    command.env("GIT_CEILING_DIRECTORIES", git_ceiling(repo_root));
    command
}

#[cfg(test)]
type GitCommandCheck = Box<dyn Fn(&str)>;

#[cfg(test)]
thread_local! {
    pub(crate) static GIT_COMMANDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static GIT_COMMAND_CHECK: std::cell::RefCell<Option<GitCommandCheck>> =
        const { std::cell::RefCell::new(None) };
}

fn run(repo_root: &Path, op: &str, args: &[&str]) -> Result<Output, GitReadError> {
    #[cfg(test)]
    {
        GIT_COMMANDS.with(|commands| commands.set(commands.get() + 1));
        GIT_COMMAND_CHECK.with_borrow(|check| {
            if let Some(check) = check {
                check(op);
            }
        });
    }
    let started = std::time::Instant::now();
    let reads = DiskReadMeasurement::start();
    let mut command = git_command(repo_root);
    command.args(args);
    let result = tui_pane::capture_measured_output(&mut command);
    let child_reads = result
        .as_ref()
        .map_or(DiskReadBytes::Unavailable, |(_, bytes)| *bytes);
    let read_bytes = reads.finish().plus(child_reads);
    let output = result.map(|(output, _)| output);
    let status = output
        .as_ref()
        .ok()
        .and_then(|out| out.status.code())
        .map_or_else(|| "signal".to_string(), |code| code.to_string());
    tracing::trace!(
        target: PERF_LOG_TARGET,
        elapsed_ms = tui_pane::perf_log_ms(started.elapsed().as_millis()),
        repo_root = %repo_root.display(),
        op,
        status,
        read_bytes = %read_bytes,
        "git_info_get_call"
    );
    output.map_err(|error| GitReadError::logged(op, GitReadCause::NotStarted(error.kind())))
}

fn rejected(op: &str, output: &Output) -> GitReadError {
    let cause = output
        .status
        .code()
        .map_or(GitReadCause::Signalled, |code| GitReadCause::Exited {
            code,
            stderr: String::from_utf8_lossy(&output.stderr)
                .lines()
                .next()
                .unwrap_or_default()
                .to_string(),
        });
    GitReadError::logged(op, cause)
}

pub(in crate::project) fn git_output_logged(
    repo_root: &Path,
    op: &str,
    args: &[&str],
) -> Result<GitStdout, GitReadError> {
    let output = run(repo_root, op, args)?;
    if output.status.success() {
        Ok(GitStdout(
            String::from_utf8_lossy(&output.stdout).into_owned(),
        ))
    } else {
        Err(rejected(op, &output))
    }
}

pub(in crate::project) fn git_answer_logged(
    repo_root: &Path,
    op: &str,
    args: &[&str],
) -> Result<GitAnswer, GitReadError> {
    let output = run(repo_root, op, args)?;
    match output.status.code() {
        Some(0) => Ok(GitAnswer::Yes(GitStdout(
            String::from_utf8_lossy(&output.stdout).into_owned(),
        ))),
        Some(1) => Ok(GitAnswer::No),
        Some(_) | None => Err(rejected(op, &output)),
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use tempfile::TempDir;

    use super::*;

    pub(in crate::project::git) fn run_git(dir: &Path, args: &[&str]) {
        assert!(
            std::process::Command::new(crate::test_support::git_binary())
                .args(args)
                .current_dir(dir)
                .output()
                .expect("git")
                .status
                .success()
        );
    }

    /// A repository on `main` with one commit that holds `files`. Each file is
    /// 10 s older than the index. Git then trusts the file stats of the index
    /// entries, as it does in a checkout that is not new.
    pub(in crate::project::git) fn committed_repo(files: &[(&str, &str)]) -> TempDir {
        let repo = tempfile::tempdir().expect("fixture");
        let older = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
        for (name, text) in files {
            let path = repo.path().join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("fixture directory");
            }
            std::fs::write(&path, text).expect("fixture file");
            std::fs::File::options()
                .write(true)
                .open(&path)
                .expect("fixture file")
                .set_modified(older)
                .expect("fixture time");
        }
        crate::test_support::init_git_repo(repo.path());
        repo
    }

    /// Stop Git discovery at the temporary directory, even when a test resolves symlinks.
    pub(in crate::project::git) fn git_ceiling(directory: &Path) -> &'static Path {
        static TEMP_DIR: OnceLock<PathBuf> = OnceLock::new();
        static RESOLVED: OnceLock<PathBuf> = OnceLock::new();
        let temp = TEMP_DIR.get_or_init(std::env::temp_dir);
        if directory.starts_with(temp) {
            return temp;
        }
        RESOLVED.get_or_init(|| {
            temp.canonicalize()
                .expect("resolve the temporary directory")
        })
    }

    #[test]
    fn git_output_logged_fails_on_a_non_zero_exit() -> Result<(), &'static str> {
        let tmp = tempfile::tempdir().expect("create runner fixture");
        crate::test_support::init_git_repo(tmp.path());
        let missing = git_output_logged(
            tmp.path(),
            "missing",
            &["rev-parse", "--verify", "refs/heads/nope"],
        );
        assert!(matches!(
            missing,
            Err(GitReadError {
                cause: GitReadCause::Exited { code: 128, .. },
                ..
            })
        ));
        assert!(git_output_logged(tmp.path(), "head", &["rev-parse", "HEAD"]).is_ok());
        assert!(matches!(
            git_answer_logged(
                tmp.path(),
                "missing",
                &["show-ref", "--verify", "--quiet", "refs/heads/nope"]
            ),
            Ok(GitAnswer::No)
        ));
        let AbbreviatedHeadProbe::SymbolicBranch(head) = get_current_branch(tmp.path()) else {
            return Err("expected a named branch in the test repository");
        };
        let reference = format!("refs/heads/{head}");
        assert!(matches!(
            git_answer_logged(
                tmp.path(),
                "present",
                &["show-ref", "--verify", "--quiet", &reference]
            ),
            Ok(GitAnswer::Yes(_))
        ));
        std::fs::write(tmp.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        assert!(
            git_answer_logged(
                tmp.path(),
                "corrupt",
                &["show-ref", "--verify", "--quiet", &reference]
            )
            .is_err()
        );
        Ok(())
    }
}
