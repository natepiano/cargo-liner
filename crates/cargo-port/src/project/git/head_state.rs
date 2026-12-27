use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::constants::GIT_HEAD;
use super::constants::GIT_QUIET_SHORT_ARG;
use super::constants::GIT_REV_PARSE_COMMAND;
use super::constants::GIT_SHORT_HEAD_ARG;
use super::constants::GIT_SYMBOLIC_REF_COMMAND;
use super::constants::GIT_VERIFY_ARG;
use super::support;
use super::support::AbbreviatedHeadProbe;
use super::support::GitAnswer;
use super::support::HeadBranch;

/// The resolved state of `HEAD` for a checkout.
///
/// Replaces the older `branch: Option<String>` field, which conflated distinct cases:
/// - `Unborn`: repo exists but has no commits.
/// - `Unreadable`: git cannot read the HEAD file or the ref it names.
/// - `Branch(name)`: `HEAD` points at the named branch.
/// - `Detached { short_sha }`: `HEAD` is a detached commit; `short_sha` is the 8-char abbreviation
///   (matching `ls_tree_submodule_commits`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum HeadState {
    /// git could not read `HEAD`: the HEAD file or the ref it names is missing or corrupt.
    Unreadable,
    Unborn,
    Branch(String),
    Detached {
        short_sha: String,
    },
}

impl HeadState {
    /// Read the branch name or the state that prevents a branch name.
    pub(crate) const fn branch_name(&self) -> HeadBranch<'_> {
        match self {
            Self::Branch(name) => HeadBranch::Named(name.as_str()),
            Self::Detached { .. } => HeadBranch::Detached,
            Self::Unborn => HeadBranch::Unborn,
            Self::Unreadable => HeadBranch::Unreadable,
        }
    }

    /// Short display label, suitable for compact UI like the finder
    /// column. `Branch(name)` → `name`, `Detached { short_sha }` →
    /// `"detached @ <short_sha>"`, `Unborn` / `Unreadable` → `""`.
    pub(crate) fn display_label(&self) -> String {
        match self {
            Self::Branch(name) => name.clone(),
            Self::Detached { short_sha } => format!("detached @ {short_sha}"),
            Self::Unreadable | Self::Unborn => String::new(),
        }
    }
}

/// Resolve `HEAD` using the exit status of each git probe.
///
/// | Abbreviated HEAD | Follow-up | State |
/// | --- | --- | --- |
/// | Branch name, exit 0 | None | Branch |
/// | HEAD, exit 0 | Verified short SHA, exit 0 and non-empty | Detached |
/// | HEAD, exit 0 | Verification fails or is empty | Unreadable |
/// | No successful abbreviated HEAD | symbolic-ref exits 0 | Unborn |
/// | No successful abbreviated HEAD | symbolic-ref fails | Unreadable |
pub(super) fn resolve_head_state(repo_root: &Path) -> HeadState {
    match support::get_current_branch(repo_root) {
        AbbreviatedHeadProbe::Unavailable => unborn_or_unreadable(repo_root),
        AbbreviatedHeadProbe::DetachedHead => support::git_output_logged(
            repo_root,
            "rev_parse_short_head",
            &[
                GIT_REV_PARSE_COMMAND,
                GIT_VERIFY_ARG,
                GIT_QUIET_SHORT_ARG,
                GIT_SHORT_HEAD_ARG,
                GIT_HEAD,
            ],
        )
        .ok()
        .and_then(|output| {
            let sha = output.trimmed().to_string();
            if sha.is_empty() { None } else { Some(sha) }
        })
        .map_or(HeadState::Unreadable, |short_sha| HeadState::Detached {
            short_sha,
        }),
        AbbreviatedHeadProbe::SymbolicBranch(name) => HeadState::Branch(name),
    }
}

/// A symbolic HEAD with no readable commit is unborn; a failed symbolic
/// reference probe means git cannot read HEAD.
fn unborn_or_unreadable(repo_root: &Path) -> HeadState {
    match support::git_answer_logged(
        repo_root,
        "symbolic_ref_head",
        &[GIT_SYMBOLIC_REF_COMMAND, GIT_QUIET_SHORT_ARG, GIT_HEAD],
    ) {
        Ok(GitAnswer::Yes(_)) => HeadState::Unborn,
        Ok(GitAnswer::No) | Err(_) => HeadState::Unreadable,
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
    fn head_state_branch_name_for_branch() {
        let h = HeadState::Branch("main".to_string());
        assert_eq!(h.branch_name(), HeadBranch::Named("main"));
    }

    #[test]
    fn head_state_branch_name_for_detached() {
        let h = HeadState::Detached {
            short_sha: "abc12345".to_string(),
        };
        assert_eq!(h.branch_name(), HeadBranch::Detached);
    }

    #[test]
    fn head_state_branch_name_for_unborn() {
        assert_eq!(HeadState::Unborn.branch_name(), HeadBranch::Unborn);
    }

    #[test]
    fn head_state_display_label() {
        assert_eq!(HeadState::Branch("dev".to_string()).display_label(), "dev");
        assert_eq!(
            HeadState::Detached {
                short_sha: "deadbeef".to_string(),
            }
            .display_label(),
            "detached @ deadbeef"
        );
        assert_eq!(HeadState::Unborn.display_label(), "");
    }

    #[test]
    fn head_state_serde_round_trip() {
        for state in [
            HeadState::Unreadable,
            HeadState::Unborn,
            HeadState::Branch("feat/x".to_string()),
            HeadState::Detached {
                short_sha: "01234567".to_string(),
            },
        ] {
            let json = serde_json::to_string(&state).expect("serialize");
            let back: HeadState = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(state, back);
        }
    }

    #[test]
    fn resolve_head_state_reports_unreadable_head_not_unborn() {
        let corrupt_head = tempfile::tempdir().expect("create corrupt HEAD fixture");
        crate::test_support::init_git_repo(corrupt_head.path());
        std::fs::write(corrupt_head.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        assert_eq!(
            resolve_head_state(corrupt_head.path()),
            HeadState::Unreadable
        );

        let corrupt_ref = tempfile::tempdir().expect("create corrupt ref fixture");
        crate::test_support::init_git_repo(corrupt_ref.path());
        let head = std::fs::read_to_string(corrupt_ref.path().join(".git/HEAD"))
            .expect("read symbolic HEAD");
        let branch_ref = head.trim().strip_prefix("ref: ").expect("HEAD names a ref");
        std::fs::write(corrupt_ref.path().join(".git").join(branch_ref), "zzzz\n")
            .expect("corrupt branch ref");
        assert_eq!(
            resolve_head_state(corrupt_ref.path()),
            HeadState::Unreadable
        );

        let unborn = tempfile::tempdir().expect("create unborn fixture");
        let output = std::process::Command::new(crate::test_support::git_binary())
            .arg("init")
            .current_dir(unborn.path())
            .output()
            .expect("initialize unborn repository");
        assert!(output.status.success());
        assert_eq!(resolve_head_state(unborn.path()), HeadState::Unborn);

        let intact = tempfile::tempdir().expect("create intact fixture");
        crate::test_support::init_git_repo(intact.path());
        assert!(matches!(
            resolve_head_state(intact.path()),
            HeadState::Branch(_)
        ));
    }
}
