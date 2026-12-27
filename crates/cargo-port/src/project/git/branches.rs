use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::constants::GIT_ABBREV_REF_ARG;
use super::constants::GIT_FOR_EACH_REF_COMMAND;
use super::constants::GIT_FORMAT_UPSTREAM_SHORT_ARG;
use super::constants::GIT_HEAD;
use super::constants::GIT_LOCAL_BRANCH_REF_PREFIX;
use super::constants::GIT_ORIGIN_HEAD_REF;
use super::constants::GIT_QUIET_ARG;
use super::constants::GIT_QUIET_SHORT_ARG;
use super::constants::GIT_REMOTE_HEAD_REF_SUFFIX;
use super::constants::GIT_REMOTE_ORIGIN_PREFIX;
use super::constants::GIT_REMOTE_REF_PREFIX;
use super::constants::GIT_REV_PARSE_COMMAND;
use super::constants::GIT_SHORT_ARG;
use super::constants::GIT_SHORT_HEAD_ARG;
use super::constants::GIT_SHOW_REF_COMMAND;
use super::constants::GIT_SYMBOLIC_REF_COMMAND;
use super::constants::GIT_VERIFY_ARG;
use super::support;
use super::support::GitAnswer;
use super::support::GitReadError;
use crate::config::CargoPortConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeadBranch<'a> {
    Named(&'a str),
    Detached,
    Unborn,
    Unreadable,
}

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

/// The upstream ref confirmed by git for this checkout.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) enum TrackedRef {
    Named(String),
    #[default]
    Untracked,
    Unreadable,
}

/// What a successful ref-presence query answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RefPresence {
    Present,
    Absent,
}

/// A branch lookup distinguishes absence from a failed git read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) enum ResolvedBranch {
    Named(String),
    #[default]
    NotFound,
    Unreadable,
}

pub(super) enum AbbreviatedHeadProbe {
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

pub(super) fn get_current_branch(repo_root: &Path) -> AbbreviatedHeadProbe {
    support::git_output_logged(
        repo_root,
        "rev_parse_head",
        &[GIT_REV_PARSE_COMMAND, GIT_ABBREV_REF_ARG, GIT_HEAD],
    )
    .map_or(AbbreviatedHeadProbe::Unavailable, |output| {
        AbbreviatedHeadProbe::from(output.trimmed())
    })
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
    match get_current_branch(repo_root) {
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

pub(super) fn get_upstream_branch(repo_root: &Path, head: &HeadState) -> TrackedRef {
    match head {
        HeadState::Unreadable => TrackedRef::Unreadable,
        HeadState::Unborn | HeadState::Detached { .. } => TrackedRef::Untracked,
        HeadState::Branch(name) => {
            let reference = format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{name}");
            match support::git_output_logged(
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

/// Resolve the repo's default branch from origin/HEAD.
pub(super) fn get_default_branch(repo_root: &Path) -> ResolvedBranch {
    match support::git_answer_logged(
        repo_root,
        "symbolic_ref_origin_head",
        &[
            GIT_SYMBOLIC_REF_COMMAND,
            GIT_QUIET_SHORT_ARG,
            GIT_SHORT_ARG,
            GIT_ORIGIN_HEAD_REF,
        ],
    ) {
        Ok(GitAnswer::Yes(output)) => output
            .trimmed()
            .strip_prefix(GIT_REMOTE_ORIGIN_PREFIX)
            .filter(|name| !name.is_empty())
            .map_or(ResolvedBranch::NotFound, |name| {
                ResolvedBranch::Named(name.to_string())
            }),
        Ok(GitAnswer::No) => ResolvedBranch::NotFound,
        Err(_) => ResolvedBranch::Unreadable,
    }
}

/// Try, in order: the checkout upstream on this remote, the remote HEAD,
/// the repository default branch, the current branch, the configured main
/// branch, and the configured alternative primary branches.
/// Stop on unreadable evidence; only a documented negative advances to
/// the next tracked-ref candidate.
pub(super) fn resolve_tracked_ref(
    repo_root: &Path,
    remote_name: &str,
    current_upstream: &TrackedRef,
    default_branch: &ResolvedBranch,
    current_branch: HeadBranch<'_>,
    cargo_port_config: &CargoPortConfig,
) -> TrackedRef {
    try_resolve_tracked_ref(
        repo_root,
        remote_name,
        current_upstream,
        default_branch,
        current_branch,
        cargo_port_config,
    )
    .unwrap_or(TrackedRef::Unreadable)
}

fn try_resolve_tracked_ref(
    repo_root: &Path,
    remote_name: &str,
    current_upstream: &TrackedRef,
    default_branch: &ResolvedBranch,
    current_branch: HeadBranch<'_>,
    cargo_port_config: &CargoPortConfig,
) -> Result<TrackedRef, GitReadError> {
    let prefix = format!("{remote_name}/");
    match current_upstream {
        TrackedRef::Unreadable => return Ok(TrackedRef::Unreadable),
        TrackedRef::Named(name) if name.starts_with(&prefix) => {
            return Ok(TrackedRef::Named(name.clone()));
        },
        TrackedRef::Named(_) | TrackedRef::Untracked => {},
    }
    let remote_head = format!("{GIT_REMOTE_REF_PREFIX}{remote_name}{GIT_REMOTE_HEAD_REF_SUFFIX}");
    match support::git_answer_logged(
        repo_root,
        &format!("symbolic_ref_{remote_name}_head"),
        &[
            GIT_SYMBOLIC_REF_COMMAND,
            GIT_QUIET_SHORT_ARG,
            GIT_SHORT_ARG,
            &remote_head,
        ],
    )? {
        GitAnswer::Yes(output) if output.trimmed().starts_with(&prefix) => {
            return Ok(TrackedRef::Named(output.trimmed().to_string()));
        },
        GitAnswer::Yes(_) | GitAnswer::No => {},
    }
    match default_branch {
        ResolvedBranch::Unreadable => return Ok(TrackedRef::Unreadable),
        ResolvedBranch::Named(name) => {
            if remote_ref_exists(repo_root, remote_name, name)? == RefPresence::Present {
                return Ok(TrackedRef::Named(format!("{prefix}{name}")));
            }
        },
        ResolvedBranch::NotFound => {},
    }
    let current_branch = match current_branch {
        HeadBranch::Named(name) => Some(name),
        HeadBranch::Detached | HeadBranch::Unborn | HeadBranch::Unreadable => None,
    };
    for name in current_branch
        .into_iter()
        .chain(std::iter::once(cargo_port_config.tui.main_branch.as_str()))
        .chain(
            cargo_port_config
                .tui
                .other_primary_branches
                .iter()
                .map(String::as_str),
        )
    {
        if remote_ref_exists(repo_root, remote_name, name)? == RefPresence::Present {
            return Ok(TrackedRef::Named(format!("{prefix}{name}")));
        }
    }
    Ok(TrackedRef::Untracked)
}

fn remote_ref_exists(
    repo_root: &Path,
    remote_name: &str,
    branch: &str,
) -> Result<RefPresence, GitReadError> {
    ref_presence(
        repo_root,
        &format!("{GIT_REMOTE_REF_PREFIX}{remote_name}/{branch}"),
    )
}

/// The caller reads the configuration once for all its probes.
pub(super) fn resolve_local_main_branch(
    repo_root: &Path,
    config: &CargoPortConfig,
) -> ResolvedBranch {
    for name in std::iter::once(config.tui.main_branch.as_str())
        .chain(config.tui.other_primary_branches.iter().map(String::as_str))
    {
        match local_branch_exists(repo_root, name) {
            Ok(RefPresence::Present) => return ResolvedBranch::Named(name.to_string()),
            Ok(RefPresence::Absent) => {},
            Err(_) => return ResolvedBranch::Unreadable,
        }
    }
    ResolvedBranch::NotFound
}

fn local_branch_exists(repo_root: &Path, branch: &str) -> Result<RefPresence, GitReadError> {
    ref_presence(repo_root, &format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{branch}"))
}

fn ref_presence(repo_root: &Path, reference: &str) -> Result<RefPresence, GitReadError> {
    support::git_answer_logged(
        repo_root,
        "show_ref",
        &[
            GIT_SHOW_REF_COMMAND,
            GIT_VERIFY_ARG,
            GIT_QUIET_ARG,
            reference,
        ],
    )
    .map(|answer| match answer {
        GitAnswer::Yes(_) => RefPresence::Present,
        GitAnswer::No => RefPresence::Absent,
    })
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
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

    #[test]
    fn existence_checks_tell_absent_from_unreadable() {
        let tmp = tempfile::tempdir().expect("create refs fixture");
        crate::test_support::init_git_repo(tmp.path());
        assert_eq!(
            local_branch_exists(tmp.path(), "nope").expect("read missing local ref"),
            RefPresence::Absent
        );
        assert_eq!(
            remote_ref_exists(tmp.path(), "origin", "main").expect("read missing remote ref"),
            RefPresence::Absent
        );
        let config = CargoPortConfig::default();
        assert_eq!(
            resolve_tracked_ref(
                tmp.path(),
                "origin",
                &TrackedRef::Untracked,
                &ResolvedBranch::NotFound,
                HeadBranch::Unborn,
                &config
            ),
            TrackedRef::Untracked
        );
        assert_eq!(get_default_branch(tmp.path()), ResolvedBranch::NotFound);
        std::fs::write(tmp.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        assert!(local_branch_exists(tmp.path(), "nope").is_err());
        assert!(remote_ref_exists(tmp.path(), "origin", "main").is_err());
        assert_eq!(
            resolve_tracked_ref(
                tmp.path(),
                "origin",
                &TrackedRef::Untracked,
                &ResolvedBranch::NotFound,
                HeadBranch::Unborn,
                &config
            ),
            TrackedRef::Unreadable
        );
        assert_eq!(get_default_branch(tmp.path()), ResolvedBranch::Unreadable);
    }
}
