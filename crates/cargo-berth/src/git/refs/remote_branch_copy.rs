//! The names and the fetch command that a refusal text gives for the copy of a remote branch.

use super::GIT_LOCAL_BRANCH_REF_PREFIX;
use super::GitError;
use super::OperationObjectReader;
use crate::git::constants::GIT_TRACKING_REF_PREFIX;
use crate::git::object::BranchUpstream;
use crate::git::remote::UpstreamBranch;

/// The local copy of a remote branch, in the words of a user.
pub(crate) struct RemoteBranchCopy {
    /// The short name of the copy, such as `origin/main`.
    pub(crate) name:          String,
    /// The configured name of the remote. The name of the copy does not always start with it.
    pub(crate) remote:        String,
    /// The command that updates the copy.
    pub(crate) fetch_command: String,
}

impl RemoteBranchCopy {
    /// The copy that judges a merge into this branch. A branch with no remote has none.
    pub(crate) fn of(
        objects: &OperationObjectReader,
        branch: &str,
    ) -> Result<Option<Self>, GitError> {
        let reference = format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{branch}");
        let Some(upstream) = objects.upstream_references()?.get(&reference) else {
            return Ok(None);
        };
        let Some(name) = upstream
            .proof_reference()
            .and_then(|copy| copy.as_str().strip_prefix(GIT_TRACKING_REF_PREFIX))
        else {
            return Ok(None);
        };
        let UpstreamBranch {
            remote,
            remote_reference,
            tracking_reference,
        } = UpstreamBranch::read(objects.root(), branch)?;
        let fetch_command = match upstream {
            // Without a refspec, a plain fetch does not update the copy.
            BranchUpstream::Unmapped(_) => {
                let remote_branch = remote_reference
                    .strip_prefix(GIT_LOCAL_BRANCH_REF_PREFIX)
                    .unwrap_or(&remote_reference);
                format!("git fetch {remote} +{remote_branch}:{tracking_reference}")
            },
            BranchUpstream::Configured(_) | BranchUpstream::Unconfigured => {
                format!("git fetch {remote}")
            },
        };
        Ok(Some(Self {
            name: name.to_owned(),
            remote,
            fetch_command,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::RemoteBranchCopy;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::object::OperationObjectReader;

    /// Read the copy for a `main` that follows `main` of this remote.
    fn copy_of_main(
        remote: &str,
        fetch_refspecs: &[&str],
    ) -> FixtureResult<(String, String, String)> {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["config", &format!("remote.{remote}.url"), "."])?;
        for refspec in fetch_refspecs {
            fixture.git(&["config", &format!("remote.{remote}.fetch"), refspec])?;
        }
        fixture.git(&["config", "branch.main.remote", remote])?;
        fixture.git(&["config", "branch.main.merge", "refs/heads/main"])?;
        let RemoteBranchCopy {
            name,
            remote,
            fetch_command,
        } = RemoteBranchCopy::of(&OperationObjectReader::new(fixture.root()), "main")?
            .ok_or("main should follow a remote branch")?;
        Ok((name, remote, fetch_command))
    }

    #[test]
    fn a_remote_name_with_a_slash_stays_complete() -> FixtureResult {
        assert_eq!(
            copy_of_main("team/origin", &["+refs/heads/*:refs/remotes/team/origin/*"])?,
            (
                "team/origin/main".to_owned(),
                "team/origin".to_owned(),
                "git fetch team/origin".to_owned(),
            )
        );
        Ok(())
    }

    #[test]
    fn a_remote_name_with_a_slash_and_no_refspec_gets_an_explicit_fetch() -> FixtureResult {
        assert_eq!(
            copy_of_main("team/origin", &[])?,
            (
                "team/origin/main".to_owned(),
                "team/origin".to_owned(),
                "git fetch team/origin +main:refs/remotes/team/origin/main".to_owned(),
            )
        );
        Ok(())
    }

    #[test]
    fn a_copy_in_a_different_folder_names_its_configured_remote() -> FixtureResult {
        assert_eq!(
            copy_of_main("origin", &["+refs/heads/*:refs/remotes/mirror/*"])?,
            (
                "mirror/main".to_owned(),
                "origin".to_owned(),
                "git fetch origin".to_owned(),
            )
        );
        Ok(())
    }
}
