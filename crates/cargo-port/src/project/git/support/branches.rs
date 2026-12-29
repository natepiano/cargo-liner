use std::path::Path;

use serde::Serialize;

use super::git_output_logged;
use crate::project::git::constants::GIT_ABBREV_REF_ARG;
use crate::project::git::constants::GIT_FOR_EACH_REF_COMMAND;
use crate::project::git::constants::GIT_FORMAT_UPSTREAM_SHORT_ARG;
use crate::project::git::constants::GIT_HEAD;
use crate::project::git::constants::GIT_LOCAL_BRANCH_REF_PREFIX;
use crate::project::git::constants::GIT_REV_PARSE_COMMAND;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeadBranch<'a> {
    Named(&'a str),
    Detached,
    Unborn,
    Unreadable,
}

/// The upstream ref confirmed by git for this checkout.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) enum TrackedRef {
    Named(String),
    #[default]
    Untracked,
    Unreadable,
}

pub(in crate::project::git) enum AbbreviatedHeadProbe {
    Unavailable,
    SymbolicBranch(String),
    DetachedHead,
}

impl From<&str> for AbbreviatedHeadProbe {
    fn from(name: &str) -> Self {
        match name {
            "" => Self::Unavailable,
            GIT_HEAD => Self::DetachedHead,
            name => Self::SymbolicBranch(name.to_string()),
        }
    }
}

pub(in crate::project::git) fn get_current_branch(repo_root: &Path) -> AbbreviatedHeadProbe {
    git_output_logged(
        repo_root,
        "rev_parse_head",
        &[GIT_REV_PARSE_COMMAND, GIT_ABBREV_REF_ARG, GIT_HEAD],
    )
    .map_or(AbbreviatedHeadProbe::Unavailable, |output| {
        AbbreviatedHeadProbe::from(output.trimmed())
    })
}

pub(in crate::project::git) fn get_upstream_branch(
    repo_root: &Path,
    head: HeadBranch<'_>,
) -> TrackedRef {
    match head {
        HeadBranch::Unreadable => TrackedRef::Unreadable,
        HeadBranch::Unborn | HeadBranch::Detached => TrackedRef::Untracked,
        HeadBranch::Named(name) => {
            let reference = format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{name}");
            match git_output_logged(
                repo_root,
                "upstream",
                &[
                    GIT_FOR_EACH_REF_COMMAND,
                    GIT_FORMAT_UPSTREAM_SHORT_ARG,
                    &reference,
                ],
            ) {
                Ok(output) if output.trimmed().is_empty() => TrackedRef::Untracked,
                Ok(output) => TrackedRef::Named(output.trimmed().to_string()),
                Err(_) => TrackedRef::Unreadable,
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abbreviated_head_probe_distinguishes_empty_detached_and_named_branches() {
        assert!(matches!(
            AbbreviatedHeadProbe::from(""),
            AbbreviatedHeadProbe::Unavailable
        ));
        assert!(matches!(
            AbbreviatedHeadProbe::from(GIT_HEAD),
            AbbreviatedHeadProbe::DetachedHead
        ));
        assert!(matches!(
            AbbreviatedHeadProbe::from("main"),
            AbbreviatedHeadProbe::SymbolicBranch(name) if name == "main"
        ));
    }
}
