//! The hook directory Git resolves after applying `core.hooksPath`.

use std::path::Path;
use std::path::PathBuf;

use super::command;
use super::constants::GIT_HOOKS_PATH;
use super::constants::GIT_PATH_ARG;
use super::constants::GIT_PATH_FORMAT_ABSOLUTE_ARG;
use super::constants::GIT_REV_PARSE_COMMAND;
use super::error::GitError;
use super::error::GitOutputSource;

/// Resolve the hook directory Git uses after applying `core.hooksPath`.
pub(crate) fn hooks_directory(repository_root: &Path) -> Result<PathBuf, GitError> {
    let reply = command::query(
        repository_root,
        [
            GIT_REV_PARSE_COMMAND,
            GIT_PATH_FORMAT_ABSOLUTE_ARG,
            GIT_PATH_ARG,
            GIT_HOOKS_PATH,
        ],
    )?
    .success()?;
    let output = reply.output;
    let hooks_directory = GitOutputSource::Child(&reply.source).text(output.stdout)?;
    Ok(PathBuf::from(hooks_directory.trim()))
}
