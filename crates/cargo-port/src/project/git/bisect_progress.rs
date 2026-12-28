use std::path::Path;

use serde::Serialize;

use super::constants::GIT_BISECT_BAD_REF;
use super::constants::GIT_BISECT_GOOD_REF_PREFIX;
use super::constants::GIT_BISECT_REFS_PREFIX;
use super::constants::GIT_BISECT_START_FILE;
use super::constants::GIT_BISECT_VARS_ARG;
use super::constants::GIT_FOR_EACH_REF_COMMAND;
use super::constants::GIT_FORMAT_REFNAME_ARG;
use super::constants::GIT_NOT_ARG;
use super::constants::GIT_REV_LIST_COMMAND;
use super::directories;
use super::directories::CheckoutGitDirectory;
use super::support;
use super::support::GitReadError;

/// `BadBisectBound` records whether `bisect_progress` has seen the bad bound.
enum BadBisectBound {
    Missing,
    Marked,
}

/// `BisectRefRole` distinguishes the bounds from refs unrelated to bisect progress.
enum BisectRefRole<'a> {
    Bad,
    Good(&'a str),
    Unrelated,
}

impl<'a> From<&'a str> for BisectRefRole<'a> {
    fn from(refname: &'a str) -> Self {
        if refname == GIT_BISECT_BAD_REF {
            Self::Bad
        } else if refname.starts_with(GIT_BISECT_GOOD_REF_PREFIX) {
            Self::Good(refname)
        } else {
            Self::Unrelated
        }
    }
}

/// `BisectVariable` identifies the required revision and step counts in Git output.
enum BisectVariable<'a> {
    Revisions(&'a str),
    Steps(&'a str),
    Unrelated,
}

impl<'a> From<&'a str> for BisectVariable<'a> {
    fn from(line: &'a str) -> Self {
        line.strip_prefix("bisect_nr=").map_or_else(
            || {
                line.strip_prefix("bisect_steps=")
                    .map_or(Self::Unrelated, Self::Steps)
            },
            Self::Revisions,
        )
    }
}

/// Progress of an in-flight `git bisect`.
///
/// `git bisect` checks out each candidate in detached `HEAD`, so this is
/// the only context where the Git pane reports position-in-history rather
/// than just the detached SHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum BisectProgress {
    /// Bisect started, but a known-good and known-bad commit are not both
    /// marked yet, so git cannot estimate the remaining work.
    Awaiting,
    /// Git could not read or estimate the active bisect.
    Unreadable,
    /// Narrowing the range, carrying git's own remaining-work estimate:
    /// `revisions` left to test and the rough `steps` count.
    Narrowing { revisions: usize, steps: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CheckoutBisect {
    Unavailable,
    Inactive,
    Active(BisectProgress),
}

impl CheckoutBisect {
    pub(crate) const fn progress(&self) -> Option<&BisectProgress> {
        match self {
            Self::Active(progress) => Some(progress),
            Self::Unavailable | Self::Inactive => None,
        }
    }
}

impl Serialize for CheckoutBisect {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.progress().serialize(serializer)
    }
}

/// Git creates `BISECT_START` on start and removes it on reset.
/// Check it before `bisect_progress` starts any process.
pub(super) fn bisect_progress(repo_root: &Path) -> CheckoutBisect {
    let CheckoutGitDirectory::Resolved(git_dir) = directories::resolve_git_dir(repo_root) else {
        return CheckoutBisect::Unavailable;
    };
    if !git_dir.as_path().join(GIT_BISECT_START_FILE).exists() {
        return CheckoutBisect::Inactive;
    }

    let refs = support::git_output_logged(
        repo_root,
        "bisect_refs",
        &[
            GIT_FOR_EACH_REF_COMMAND,
            GIT_FORMAT_REFNAME_ARG,
            GIT_BISECT_REFS_PREFIX,
        ],
    );
    let Ok(refs) = refs else {
        return CheckoutBisect::Active(BisectProgress::Unreadable);
    };

    let mut bad_bisect_bound = BadBisectBound::Missing;
    let mut good = Vec::new();
    for refname in refs.lines().map(str::trim).filter(|line| !line.is_empty()) {
        match BisectRefRole::from(refname) {
            BisectRefRole::Bad => bad_bisect_bound = BadBisectBound::Marked,
            BisectRefRole::Good(refname) => good.push(refname.to_string()),
            BisectRefRole::Unrelated => {},
        }
    }

    // `BisectProgress::Awaiting` is returned until `bad_bisect_bound` is `BadBisectBound::Marked`
    // and `good` is nonempty: Git needs both bounds to estimate remaining work.
    match bad_bisect_bound {
        BadBisectBound::Missing => return CheckoutBisect::Active(BisectProgress::Awaiting),
        BadBisectBound::Marked => {},
    }
    if good.is_empty() {
        return CheckoutBisect::Active(BisectProgress::Awaiting);
    }
    CheckoutBisect::Active(bisect_vars(repo_root, &good).unwrap_or(BisectProgress::Unreadable))
}

/// Run `git rev-list --bisect-vars` over the marked range and parse the
/// `bisect_nr` (revisions left) and `bisect_steps` (rough step count)
/// fields git emits. `good` must be non-empty.
fn bisect_vars(repo_root: &Path, good: &[String]) -> Result<BisectProgress, GitReadError> {
    let mut args: Vec<&str> = vec![
        GIT_REV_LIST_COMMAND,
        GIT_BISECT_VARS_ARG,
        GIT_BISECT_BAD_REF,
        GIT_NOT_ARG,
    ];
    args.extend(good.iter().map(String::as_str));
    let output = support::git_output_logged(repo_root, "bisect_vars", &args)?;
    parse_bisect_vars(output.trimmed()).ok_or_else(|| GitReadError::unparsable("bisect_vars"))
}

/// Parse the `bisect_nr` (revisions left) and `bisect_steps` (rough step
/// count) fields from `git rev-list --bisect-vars` output. `None` if
/// either field is absent or unparseable.
fn parse_bisect_vars(stdout: &str) -> Option<BisectProgress> {
    let mut revisions = None;
    let mut steps = None;
    for line in stdout.lines() {
        match BisectVariable::from(line) {
            BisectVariable::Revisions(value) => revisions = value.trim().parse::<usize>().ok(),
            BisectVariable::Steps(value) => steps = value.trim().parse::<usize>().ok(),
            BisectVariable::Unrelated => {},
        }
    }
    Some(BisectProgress::Narrowing {
        revisions: revisions?,
        steps:     steps?,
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
    fn parse_bisect_vars_reads_nr_and_steps() {
        let stdout = "\
bisect_rev=abc123
bisect_nr=6
bisect_steps=3
bisect_good=def456
bisect_bad=789abc
bisect_all=13
";
        assert_eq!(
            parse_bisect_vars(stdout),
            Some(BisectProgress::Narrowing {
                revisions: 6,
                steps:     3,
            })
        );
    }

    #[test]
    fn parse_bisect_vars_missing_field_is_none() {
        assert_eq!(parse_bisect_vars("bisect_nr=6\n"), None);
        assert_eq!(parse_bisect_vars(""), None);
    }

    #[test]
    fn inactive_and_unavailable_keep_the_same_json_value() {
        let repo = tempfile::tempdir().expect("fixture");
        assert_eq!(bisect_progress(repo.path()), CheckoutBisect::Unavailable);
        crate::test_support::init_git_repo(repo.path());
        assert_eq!(bisect_progress(repo.path()), CheckoutBisect::Inactive);
        for state in [CheckoutBisect::Unavailable, CheckoutBisect::Inactive] {
            assert_eq!(serde_json::to_string(&state).expect("serialize"), "null");
        }
    }

    #[test]
    fn corrupt_bisect_refs_report_unreadable_progress() {
        let repo = tempfile::tempdir().expect("fixture");
        crate::test_support::init_git_repo(repo.path());
        std::fs::write(repo.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        std::fs::write(repo.path().join(".git/BISECT_START"), "main\n").expect("bisect marker");
        assert_eq!(
            bisect_progress(repo.path()),
            CheckoutBisect::Active(BisectProgress::Unreadable)
        );
    }
}
