//! The evidence a checkpoint could not use.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::process::ExitStatus;

use super::command::GitReply;
use super::error;
use super::error::GitError;
use super::paths::CheckpointRefusal;
use crate::ids::ReservationId;
use crate::scope::PathCaseError;

/// The checkpoint operation that could not use its input.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CheckpointEvidenceStep {
    Ancestry,
    ClaimBoundary,
    LaterClaimBoundary,
    CommitPaths,
    GitVersion,
    HolderHead,
    UnknownHolderPaths,
    InheritedCommit,
    InheritedTree,
    KeptCommit,
    MergeBases { holder: ReservationId },
    MissingHolderCommit { holder: ReservationId },
    MergeConflicts,
    MergeHistory,
    MergeReplay,
    MergeWithoutFiles,
    MissingTargetBranch,
    PathEncoding,
    PathScope,
    PhaseLine,
    RecoveryCommand,
    TargetBranch,
    TreeChanges,
    UnlandedCommit,
    WorktreeRegistry,
}

/// The failed operation, its input, and the reason it failed.
#[derive(Debug)]
pub(crate) struct CheckpointEvidence {
    pub(crate) step:       Option<CheckpointEvidenceStep>,
    pub(crate) opening:    String,
    pub(crate) diagnostic: String,
}

impl CheckpointEvidenceStep {
    const fn action(self) -> &'static str {
        match self {
            Self::Ancestry => "verify the ancestry of",
            Self::ClaimBoundary | Self::LaterClaimBoundary | Self::MergeWithoutFiles => {
                "select a claim boundary from"
            },
            Self::CommitPaths => "read the changed paths in",
            Self::GitVersion => "read the Git version in",
            Self::HolderHead | Self::UnknownHolderPaths => "read the holder HEAD at",
            Self::InheritedCommit => "write an inherited commit for",
            Self::InheritedTree => "read the inherited tree of",
            Self::KeptCommit => "read the kept commit",
            Self::MergeBases { .. } | Self::MissingHolderCommit { .. } => "read the merge bases of",
            Self::MergeConflicts => "verify merge conflict paths for",
            Self::MergeHistory => "read the merge history of",
            Self::MergeReplay => "replay merge",
            Self::PathEncoding | Self::PathScope => "read the reservation scope for path",
            Self::PhaseLine => "find the start of your own commits in",
            Self::RecoveryCommand => "render the recovery command for path",
            Self::MissingTargetBranch | Self::TargetBranch => {
                "verify the checkpoint against target branch"
            },
            Self::TreeChanges => "read the tree changes between",
            Self::UnlandedCommit => "read a shared unlanded commit in",
            Self::WorktreeRegistry => "read the worktree registry in",
        }
    }

    pub(crate) fn refusal(
        self,
        subject: impl Display,
        diagnostic: impl Display,
    ) -> CheckpointRefusal {
        CheckpointRefusal::UnavailableEvidence(CheckpointEvidence {
            step:       Some(self),
            opening:    format!("Cannot {} {subject}", self.action()),
            diagnostic: diagnostic.to_string(),
        })
    }

    pub(super) fn git_output(
        self,
        subject: impl Display,
        output: Result<GitReply, GitError>,
    ) -> Result<GitReply, CheckpointRefusal> {
        match output {
            Ok(reply) if reply.output.status.success() => Ok(reply),
            Ok(reply) => Err(self.refusal(
                subject,
                git_exit_diagnostic(&reply.source, reply.output.status, &reply.output.stderr),
            )),
            Err(error) => Err(self.refusal(subject, error)),
        }
    }
}

impl CheckpointRefusal {
    pub(crate) fn path_case(error: &PathCaseError) -> Self {
        Self::UnavailableEvidence(CheckpointEvidence {
            step:       None,
            opening:    error.opening().to_string(),
            diagnostic: error.cause().to_string(),
        })
    }
}

impl Display for CheckpointEvidence {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.opening, self.diagnostic)
    }
}

fn git_exit_diagnostic(command: &str, status: ExitStatus, stderr: &[u8]) -> String {
    let exit = status.code().map_or_else(
        || format!("stopped with {status}"),
        |code| format!("exited {code}"),
    );
    let stderr = String::from_utf8_lossy(stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        format!("{command} {exit}")
    } else {
        format!("{command} {exit}: {}", error::bounded_git_stderr(stderr))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Error;
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::ExitStatus;

    use super::CheckpointEvidenceStep;
    use super::CheckpointRefusal;
    use super::git_exit_diagnostic;

    #[test]
    fn ancestry_refusal_names_the_command_once() -> Result<(), Box<dyn std::error::Error>> {
        let missing = tempfile::tempdir()?.path().join("removed");
        let output =
            crate::git::command::query(&missing, ["merge-base", "--is-ancestor", "A", "B"]);
        let Err(CheckpointRefusal::UnavailableEvidence(evidence)) =
            CheckpointEvidenceStep::Ancestry.git_output("A and B", output)
        else {
            return Err("expected unavailable evidence".into());
        };
        assert_eq!(
            evidence.to_string(),
            format!(
                "Cannot verify the ancestry of A and B: Cannot run git merge-base at {}: {}",
                missing.display(),
                Error::from_raw_os_error(libc::ENOENT),
            )
        );
        Ok(())
    }

    #[test]
    fn git_exit_diagnostic_bounds_rendered_stderr_at_a_character_boundary() {
        let status = ExitStatus::from_raw(128 << 8);
        let stderr = format!(" {}雪{} ", "a".repeat(1004), "tail".repeat(10));
        assert_eq!(
            git_exit_diagnostic("git rev-list at /repo", status, stderr.as_bytes()),
            format!(
                "git rev-list at /repo exited 128: {} [stderr truncated]",
                "a".repeat(1004)
            )
        );
        assert_eq!(
            git_exit_diagnostic("git rev-list at /repo", status, b" \n "),
            "git rev-list at /repo exited 128"
        );
    }
}
