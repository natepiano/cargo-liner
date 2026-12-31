use std::path::Path;

use serde::Serialize;

use super::GitReadError;
use super::git_output_logged;
use crate::project::git::constants::GIT_COUNT_ARG;
use crate::project::git::constants::GIT_LEFT_RIGHT_ARG;
use crate::project::git::constants::GIT_REV_LIST_COMMAND;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct AheadBehind {
    pub ahead:  usize,
    pub behind: usize,
}

/// A comparison is absent only when git did not need to compare.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) enum Comparison {
    Counted(AheadBehind),
    #[default]
    NotCompared,
    Unreadable,
}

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

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::*;

    #[test]
    fn missing_comparison_ref_is_an_error() {
        let repo = tempfile::tempdir().expect("fixture");
        crate::test_support::init_git_repo(repo.path());
        assert!(parse_ahead_behind(repo.path(), "HEAD...nope", "missing_ref_test").is_err());
    }
}
