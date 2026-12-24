//! Bounded reads of a branch from its configured remote.

use std::env;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use std::time::Instant;

use super::child;
use super::command;
use super::command::GitReply;
use super::constants::DEFAULT_SSH_COMMAND;
use super::constants::GIT_ASKPASS_ENVIRONMENT;
use super::constants::GIT_FETCH_COMMAND;
use super::constants::GIT_FOR_EACH_REF_COMMAND;
use super::constants::GIT_LOCAL_BRANCH_REF_PREFIX;
use super::constants::GIT_MISSING_REMOTE_REF;
use super::constants::GIT_NO_AUTO_MAINTENANCE_ARG;
use super::constants::GIT_NO_RECURSE_SUBMODULES_ARG;
use super::constants::GIT_NO_TAGS_ARG;
use super::constants::GIT_NO_WRITE_FETCH_HEAD_ARG;
use super::constants::GIT_QUIET_ARG;
use super::constants::GIT_REF_LOCK_REFUSAL;
use super::constants::GIT_SSH_COMMAND_CONFIG_KEY;
use super::constants::GIT_SSH_COMMAND_ENVIRONMENT;
use super::constants::GIT_SSH_ENVIRONMENT;
use super::constants::GIT_TERMINAL_PROMPT_ENVIRONMENT;
use super::constants::SSH_ASKPASS_REQUIRE_ENVIRONMENT;
use super::constants::SSH_BATCH_MODE_ARG;
use super::error::GitError;
use super::error::GitOutputSource;

/// All remote reads of one command share this limit.
const REMOTE_READ_DEADLINE: Duration = Duration::from_secs(5);

/// The moment at which every remote read of one command must be complete.
#[derive(Clone, Copy)]
pub(crate) struct RemoteReadDeadline(Instant);

impl RemoteReadDeadline {
    /// Start the time of one command at its first remote read.
    pub(crate) fn start() -> Self { Self::after(REMOTE_READ_DEADLINE) }

    fn after(duration: Duration) -> Self { Self(Instant::now() + duration) }

    fn remaining(self) -> Duration { self.0.saturating_duration_since(Instant::now()) }
}

/// Why a remote gave no commit for a branch.
#[derive(Debug)]
pub(crate) enum UpstreamFetchError {
    /// The remote answered, and it does not have the branch.
    BranchMissing,
    /// The remote did not answer, or Git refused the read.
    Unanswered(GitError),
}

impl From<GitError> for UpstreamFetchError {
    fn from(error: GitError) -> Self { Self::Unanswered(error) }
}

/// Update one branch's remote-tracking ref from its configured remote.
///
/// The deadline also limits the second try. Only the tracking ref changes, so
/// every later integration proof reads the commit that the remote has now.
pub(crate) fn fetch_upstream(
    repository_root: &Path,
    branch: &str,
    deadline: RemoteReadDeadline,
) -> Result<(), UpstreamFetchError> {
    let reply = command::query(
        repository_root,
        [
            GIT_FOR_EACH_REF_COMMAND,
            "--format=%(upstream:remotename)%00%(upstream:remoteref)%00%(upstream)",
            &format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{branch}"),
        ],
    )?
    .success()?;
    let source = GitOutputSource::Child(&reply.source);
    let text = source.text(reply.output.stdout)?;
    let mut fields = text.trim_end().split('\0');
    let (Some(remote), Some(remote_reference), Some(tracking_reference)) =
        (fields.next(), fields.next(), fields.next())
    else {
        return Err(GitError::InvalidBatchObjectLine {
            source: source.description(),
            line:   text,
        }
        .into());
    };
    let refspec = format!("+{remote_reference}:{tracking_reference}");
    let mut reply = fetch(repository_root, remote, &refspec, deadline)?;
    // Another command can move the same tracking ref during this fetch.
    if String::from_utf8_lossy(&reply.output.stderr).contains(GIT_REF_LOCK_REFUSAL) {
        reply = fetch(repository_root, remote, &refspec, deadline)?;
    }
    if String::from_utf8_lossy(&reply.output.stderr).contains(GIT_MISSING_REMOTE_REF) {
        return Err(UpstreamFetchError::BranchMissing);
    }
    reply.success()?;
    Ok(())
}

fn fetch(
    repository_root: &Path,
    remote: &str,
    refspec: &str,
    deadline: RemoteReadDeadline,
) -> Result<GitReply, GitError> {
    let mut command = command::git_command(repository_root).map_err(GitError::Io)?;
    refuse_prompts(&mut command, repository_root)?;
    command.args([
        GIT_FETCH_COMMAND,
        GIT_QUIET_ARG,
        GIT_NO_TAGS_ARG,
        GIT_NO_WRITE_FETCH_HEAD_ARG,
        GIT_NO_AUTO_MAINTENANCE_ARG,
        GIT_NO_RECURSE_SUBMODULES_ARG,
        remote,
        refspec,
    ]);
    let source = child::description(&command);
    let output = child::command_output(&mut command, deadline.remaining())
        .map_err(|error| GitError::Io(command::command_error(&command, error)))?;
    Ok(GitReply { source, output })
}

/// Make Git and `ssh` fail instead of a wait for a password that no agent can type.
fn refuse_prompts(command: &mut Command, repository_root: &Path) -> Result<(), GitError> {
    command
        .env(GIT_TERMINAL_PROMPT_ENVIRONMENT, "0")
        .env(GIT_ASKPASS_ENVIRONMENT, "")
        .env(SSH_ASKPASS_REQUIRE_ENVIRONMENT, "never");
    if let Some(ssh) = ssh_command(repository_root)? {
        command.env(
            GIT_SSH_COMMAND_ENVIRONMENT,
            format!("{ssh} {SSH_BATCH_MODE_ARG}"),
        );
    }
    Ok(())
}

/// The `ssh` command line that Git would use. A program from `GIT_SSH` accepts no options here.
fn ssh_command(repository_root: &Path) -> Result<Option<String>, GitError> {
    if let Ok(selected) = env::var(GIT_SSH_COMMAND_ENVIRONMENT) {
        return Ok(Some(selected));
    }
    let configured = command::query(
        repository_root,
        ["config", "--get", GIT_SSH_COMMAND_CONFIG_KEY],
    )?;
    if configured.output.status.success() {
        let source = GitOutputSource::Child(&configured.source);
        return source
            .text(configured.output.stdout)
            .map(|configured| Some(configured.trim_end().to_owned()));
    }
    Ok(env::var_os(GIT_SSH_ENVIRONMENT)
        .is_none()
        .then(|| DEFAULT_SSH_COMMAND.to_owned()))
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;
    use std::time::Duration;
    use std::time::Instant;

    use cargo_berth_test_support::CommandDeadlineExt as _;
    use cargo_berth_test_support::fixture_git_command;
    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::RemoteReadDeadline;
    use super::UpstreamFetchError;
    use super::fetch_upstream;

    fn git(root: &Path, arguments: &[&str]) {
        let output = fixture_git_command()
            .current_dir(root)
            .args(arguments)
            .bounded_output()
            .expect("Git should run");
        assert!(output.status.success(), "{arguments:?}: {output:?}");
    }

    /// A repository whose `main` follows `main` of a remote at this URL.
    fn repository_with_remote(url: &str) -> TempDir {
        let root = tempdir().expect("repository directory");
        git(
            root.path(),
            &["init", "--quiet", "--initial-branch", "main"],
        );
        git(
            root.path(),
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "base",
            ],
        );
        git(root.path(), &["remote", "add", "origin", url]);
        git(root.path(), &["config", "branch.main.remote", "origin"]);
        git(
            root.path(),
            &["config", "branch.main.merge", "refs/heads/main"],
        );
        root
    }

    #[test]
    fn a_silent_remote_costs_one_deadline_for_all_reads() {
        let silent = TcpListener::bind("127.0.0.1:0").expect("a listener that never answers");
        let port = silent.local_addr().expect("listener address").port();
        let root = repository_with_remote(&format!("git://127.0.0.1:{port}/repository"));
        let started = Instant::now();
        let deadline = RemoteReadDeadline::after(Duration::from_millis(100));

        for _ in 0..3 {
            assert!(matches!(
                fetch_upstream(root.path(), "main", deadline),
                Err(UpstreamFetchError::Unanswered(_))
            ));
        }

        assert!(started.elapsed() < Duration::from_millis(900));
    }

    #[test]
    fn a_fetch_through_ssh_cannot_prompt() {
        let root = repository_with_remote("ssh://127.0.0.1/repository");
        let ssh = root.path().join("ssh.sh");
        let record = root.path().join("ssh.log");
        fs::write(
            &ssh,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" \"askpass=$GIT_ASKPASS\" \"require=$SSH_ASKPASS_REQUIRE\" >> '{}'\nexit 1\n",
                record.display()
            ),
        )
        .expect("ssh replacement");
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).expect("executable script");
        git(
            root.path(),
            &[
                "config",
                "core.sshCommand",
                &format!("{} -p 2222", ssh.display()),
            ],
        );

        assert!(fetch_upstream(root.path(), "main", RemoteReadDeadline::start()).is_err());

        let record = fs::read_to_string(record).expect("ssh arguments");
        assert!(record.contains("-p 2222 -oBatchMode=yes"), "{record}");
        assert!(record.contains("askpass=\nrequire=never"), "{record}");
    }
}
