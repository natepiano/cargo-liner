use std::path::Path;

use super::GitReadError;
use super::git_output_logged;
use crate::project::git::AheadBehind;
use crate::project::git::constants::GIT_COUNT_ARG;
use crate::project::git::constants::GIT_LEFT_RIGHT_ARG;
use crate::project::git::constants::GIT_REV_LIST_COMMAND;

/// Parse `git rev-list --left-right --count` output into `(ahead, behind)`.
pub(in crate::project::git) fn parse_ahead_behind(
    project_dir: &Path,
    revspec: &str,
    op_suffix: &str,
) -> Result<AheadBehind, GitReadError> {
    let op = format!("rev_list_{op_suffix}");
    let output = git_output_logged(
        project_dir,
        &op,
        &[
            GIT_REV_LIST_COMMAND,
            GIT_LEFT_RIGHT_ARG,
            GIT_COUNT_ARG,
            revspec,
        ],
    )?;
    let mut parts = output.trimmed().split_whitespace();
    let counts = parts
        .next()
        .and_then(|part| part.parse().ok())
        .zip(parts.next().and_then(|part| part.parse().ok()));
    match counts {
        Some((ahead, behind)) if parts.next().is_none() => Ok(AheadBehind { ahead, behind }),
        Some(_) | None => Err(GitReadError::unparsable(&op)),
    }
}
