//! Bounded reads of a branch from its configured remote.

use std::path::Path;

use super::child;
use super::command;
use super::command::GitReply;
use super::constants::GIT_FETCH_COMMAND;
use super::constants::GIT_FOR_EACH_REF_COMMAND;
use super::constants::GIT_LOCAL_BRANCH_REF_PREFIX;
use super::constants::GIT_NO_AUTO_MAINTENANCE_ARG;
use super::constants::GIT_NO_RECURSE_SUBMODULES_ARG;
use super::constants::GIT_NO_TAGS_ARG;
use super::constants::GIT_NO_WRITE_FETCH_HEAD_ARG;
use super::constants::GIT_QUIET_ARG;
use super::constants::GIT_REF_LOCK_REFUSAL;
use super::constants::GIT_TERMINAL_PROMPT_ENVIRONMENT;
use super::error::GitError;
use super::error::GitOutputSource;

/// Update one branch's remote-tracking ref from its configured remote.
///
/// `GIT_COMMAND_DEADLINE` limits the fetch. Only the tracking ref changes, so
/// every later integration proof reads the commit that the remote has now.
pub(crate) fn fetch_upstream(repository_root: &Path, branch: &str) -> Result<(), GitError> {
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
        });
    };
    let refspec = format!("+{remote_reference}:{tracking_reference}");
    let mut reply = fetch(repository_root, remote, &refspec)?;
    // Another command can move the same tracking ref during this fetch.
    if String::from_utf8_lossy(&reply.output.stderr).contains(GIT_REF_LOCK_REFUSAL) {
        reply = fetch(repository_root, remote, &refspec)?;
    }
    reply.success()?;
    Ok(())
}

fn fetch(repository_root: &Path, remote: &str, refspec: &str) -> Result<GitReply, GitError> {
    let mut command = command::git_command(repository_root).map_err(GitError::Io)?;
    command
        .args([
            GIT_FETCH_COMMAND,
            GIT_QUIET_ARG,
            GIT_NO_TAGS_ARG,
            GIT_NO_WRITE_FETCH_HEAD_ARG,
            GIT_NO_AUTO_MAINTENANCE_ARG,
            GIT_NO_RECURSE_SUBMODULES_ARG,
            remote,
            refspec,
        ])
        // An agent has no terminal to answer a password prompt.
        .env(GIT_TERMINAL_PROMPT_ENVIRONMENT, "0");
    let source = child::description(&command);
    let output = command::command_output(&mut command).map_err(GitError::Io)?;
    Ok(GitReply { source, output })
}
