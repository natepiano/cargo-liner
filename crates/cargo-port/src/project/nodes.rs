use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;

use super::cargo::PublishStatus;
use super::constants::NOT_GIT;
use super::git;
use super::git::CheckoutDetection;
use super::git::GIT_HEAD;
use super::git::GIT_LS_TREE_COMMAND;
use super::git::GIT_QUIET_SHORT_ARG;
use super::git::GIT_REV_PARSE_COMMAND;
use super::git::GIT_SUBMODULE_BRANCH_KEY;
use super::git::GIT_SUBMODULE_PATH_KEY;
use super::git::GIT_SUBMODULE_URL_KEY;
use super::git::GIT_TREE_SUBMODULE_MODE;
use super::git::GIT_VERIFY_ARG;
use super::git::GitAnswer;
use super::git::LocalGitState;
use super::git::WorktreeHealth;
use super::git::WorktreeStatus;
use super::git_repo::GitRepo;
use super::paths;
use super::paths::AbsolutePath;
use super::paths::DisplayPath;
use super::paths::RootDirectoryName;
use super::status::DiskMeasurement;
use super::status::LanguageStats;
use super::status::ProjectTestCountScan;
use super::status::Visibility;

#[derive(Clone, Default)]
pub(crate) enum ProjectLanguageScan {
    #[default]
    AwaitingResult,
    Collected(LanguageStats),
}

/// Shared metadata for all project types (Rust and non-Rust).
///
/// Each project stores `path` and `name` outside `ProjectInfo`.
/// This prevents changes to lookup keys through `RootItem::at_path_mut`.
#[derive(Clone, Default)]
pub(crate) struct ProjectInfo {
    pub disk:            DiskMeasurement,
    pub local_git_state: LocalGitState,
    pub language_stats:  ProjectLanguageScan,
    pub test_counts:     ProjectTestCountScan,
    pub visibility:      Visibility,
    pub worktree_health: WorktreeHealth,
    pub submodules:      Vec<Submodule>,
}

impl ProjectInfo {
    #[cfg(test)]
    #[expect(dead_code, reason = "Reserved for later-stage test helpers")]
    pub(crate) fn for_tests() -> Self { Self::default() }
}

/// Member signatures sort unnamed entries before named entries at the same path.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ProjectName<S> {
    #[default]
    Unnamed,
    Named(S),
}

pub(crate) enum CratesIoQuery<'a> {
    NotApplicable,
    NamedCrate(&'a str),
}

impl<'a> CratesIoQuery<'a> {
    pub(crate) const fn of(status: PublishStatus, name: ProjectName<&'a str>) -> Self {
        match (status, name) {
            (PublishStatus::Publishable, ProjectName::Named(name)) => Self::NamedCrate(name),
            (PublishStatus::Publishable, ProjectName::Unnamed)
            | (PublishStatus::NotPublishable, ProjectName::Unnamed | ProjectName::Named(_)) => {
                Self::NotApplicable
            },
        }
    }
}

/// Shared field access for every concrete project-list node.
///
/// Once a type implements this trait it participates in all generic
/// disk/git/visibility/enrichment logic — there is no looser tier.
pub(crate) trait ProjectFields {
    fn path(&self) -> &AbsolutePath;
    fn name(&self) -> ProjectName<&str>;
    fn visibility(&self) -> Visibility;
    fn worktree_health(&self) -> WorktreeHealth;
    fn disk_usage_bytes(&self) -> Option<u64>;
    fn git_info(&self) -> CheckoutDetection<'_>;
    fn info(&self) -> &ProjectInfo;
    fn display_path(&self) -> DisplayPath;
    fn root_directory_name(&self) -> RootDirectoryName;

    /// Git worktree status (not-git / primary / linked). Lives as a
    /// top-level identity field on each project type — not inside
    /// `ProjectInfo` — so `handle_project_refreshed` cannot accidentally
    /// overwrite the freshly-detected value when copying runtime data
    /// across a refresh.
    fn worktree_status(&self) -> &WorktreeStatus;

    /// Crates.io package name to query, when the entry corresponds to a
    /// publishable crate. The default is `CratesIoQuery::NotApplicable`.
    fn crates_io_name(&self) -> CratesIoQuery<'_> { CratesIoQuery::NotApplicable }
}

/// The commit the parent recorded for a submodule path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) enum PinnedCommit {
    Sha(String),
    #[default]
    Absent,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubmoduleUrl {
    Unspecified,
    Declared(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubmoduleTrackingBranch {
    Unspecified,
    Declared(String),
}

#[derive(Clone)]
pub(crate) enum SubmoduleRepoEnrichment {
    NotAttached,
    Attached(Box<GitRepo>),
}

impl SubmoduleRepoEnrichment {
    pub(crate) fn as_ref(&self) -> Option<&GitRepo> {
        match self {
            Self::NotAttached => None,
            Self::Attached(repo) => Some(repo),
        }
    }

    pub(crate) fn as_mut(&mut self) -> Option<&mut GitRepo> {
        match self {
            Self::NotAttached => None,
            Self::Attached(repo) => Some(repo),
        }
    }

    pub(crate) fn ensure_attached(&mut self) -> &mut GitRepo {
        match self {
            Self::Attached(repo) => repo,
            Self::NotAttached => {
                *self = Self::Attached(Box::default());
                self.ensure_attached()
            },
        }
    }
}

/// A git submodule that participates as a concrete project-list node.
#[derive(Clone)]
pub(crate) struct Submodule {
    /// The submodule name from `.gitmodules` (e.g. `glTF-IBL-Sampler`).
    pub name:          String,
    /// Absolute path on disk.
    pub path:          AbsolutePath,
    /// Relative path within the parent repo (the `path =` value).
    pub relative_path: String,
    /// Remote URL from `.gitmodules`.
    pub url:           SubmoduleUrl,
    /// Tracking branch from `.gitmodules` (if specified).
    pub branch:        SubmoduleTrackingBranch,
    /// Pinned commit SHA from `git ls-tree HEAD`.
    pub commit:        PinnedCommit,
    /// Shared metadata (git info, disk usage, etc.) — populated by
    /// background messages through the standard `at_path_mut` lookup.
    pub project_info:  ProjectInfo,
    /// Missing or uninitialized working directories can leave the context
    /// `NotAttached` before enrichment. `Attached` means only that a context exists.
    pub git_repo:      SubmoduleRepoEnrichment,
}

impl ProjectFields for Submodule {
    fn path(&self) -> &AbsolutePath { &self.path }

    fn name(&self) -> ProjectName<&str> { ProjectName::Named(&self.name) }

    fn visibility(&self) -> Visibility { self.project_info.visibility }

    fn worktree_health(&self) -> WorktreeHealth { self.project_info.worktree_health }

    fn disk_usage_bytes(&self) -> Option<u64> { self.project_info.disk.total() }

    fn git_info(&self) -> CheckoutDetection<'_> { self.project_info.local_git_state.info() }

    fn info(&self) -> &ProjectInfo { &self.project_info }

    fn display_path(&self) -> DisplayPath { self.path.display_path() }

    fn root_directory_name(&self) -> RootDirectoryName {
        RootDirectoryName(paths::directory_leaf(self.path.as_path()))
    }

    /// Submodules are not treated as worktree roots themselves — their
    /// git-ness is handled inside their parent repo. Always `NotGit`.
    fn worktree_status(&self) -> &WorktreeStatus { &NOT_GIT }
}

/// A parent tree listing, or the reason no pins can be read from it.
enum SubmodulePins {
    Listed(HashMap<String, String>),
    NoCommits,
    Unreadable,
}

impl SubmodulePins {
    fn for_path(&self, path: &str) -> PinnedCommit {
        match self {
            Self::Listed(pins) => pins
                .get(path)
                .map_or(PinnedCommit::Absent, |sha| PinnedCommit::Sha(sha.clone())),
            Self::NoCommits => PinnedCommit::Absent,
            Self::Unreadable => PinnedCommit::Unreadable,
        }
    }
}

struct SubmoduleDeclaration {
    name:          String,
    relative_path: String,
    url:           SubmoduleUrl,
    branch:        SubmoduleTrackingBranch,
}

/// Parse `.gitmodules` and resolve pinned commits for all submodules.
pub(crate) fn get_submodules(project_root: &Path) -> Vec<Submodule> {
    let gitmodules_path = project_root.join(".gitmodules");
    let Ok(content) = std::fs::read_to_string(&gitmodules_path) else {
        return Vec::new();
    };

    let declarations = parse_gitmodules(&content);
    if declarations.is_empty() {
        return Vec::new();
    }

    let commits = ls_tree_submodule_commits(project_root);
    declarations
        .into_iter()
        .map(|declaration| Submodule {
            path:          AbsolutePath::from(project_root.join(&declaration.relative_path)),
            commit:        commits.for_path(&declaration.relative_path),
            name:          declaration.name,
            relative_path: declaration.relative_path,
            url:           declaration.url,
            branch:        declaration.branch,
            project_info:  ProjectInfo::default(),
            git_repo:      SubmoduleRepoEnrichment::NotAttached,
        })
        .collect()
}

/// Parse the INI-like `.gitmodules` format into declarations.
fn parse_gitmodules(content: &str) -> Vec<SubmoduleDeclaration> {
    let mut entries: Vec<SubmoduleDeclaration> = Vec::new();
    let mut current: Option<SubmoduleDeclaration> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(header) = trimmed
            .strip_prefix("[submodule \"")
            .and_then(|s| s.strip_suffix("\"]"))
        {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(SubmoduleDeclaration {
                name:          header.to_string(),
                relative_path: String::new(),
                url:           SubmoduleUrl::Unspecified,
                branch:        SubmoduleTrackingBranch::Unspecified,
            });
        } else if let Some(ref mut entry) = current
            && let Some((key, value)) = parse_key_value(trimmed)
        {
            match key {
                GIT_SUBMODULE_PATH_KEY => entry.relative_path = value.to_string(),
                GIT_SUBMODULE_URL_KEY => entry.url = SubmoduleUrl::Declared(value.to_string()),
                GIT_SUBMODULE_BRANCH_KEY => {
                    entry.branch = SubmoduleTrackingBranch::Declared(value.to_string());
                },
                _ => {},
            }
        }
    }
    if let Some(entry) = current {
        entries.push(entry);
    }

    entries
}

/// Extract `key = value` from a trimmed config line.
fn parse_key_value(line: &str) -> Option<(&str, &str)> {
    let (key, rest) = line.split_once('=')?;
    Some((key.trim(), rest.trim()))
}

/// Run `git ls-tree HEAD` to get pinned commit SHAs for submodule paths.
///
/// Returns readable path-to-SHA pins, no pins for an unborn parent, or
/// unreadable pins when the parent's tree cannot be read.
fn ls_tree_submodule_commits(project_root: &Path) -> SubmodulePins {
    let mut map = std::collections::HashMap::new();
    let output = git::git_output_logged(
        project_root,
        "ls_tree_submodule_commits",
        &[GIT_LS_TREE_COMMAND, GIT_HEAD],
    );
    let Ok(stdout) = output else {
        return match git::git_answer_logged(
            project_root,
            "submodule_parent_head",
            &[
                GIT_REV_PARSE_COMMAND,
                GIT_QUIET_SHORT_ARG,
                GIT_VERIFY_ARG,
                GIT_HEAD,
            ],
        ) {
            Ok(GitAnswer::No) => SubmodulePins::NoCommits,
            Ok(GitAnswer::Yes(_)) | Err(_) => SubmodulePins::Unreadable,
        };
    };
    for line in stdout.lines() {
        // `GIT_TREE_SUBMODULE_MODE` identifies `stdout` entries formatted as
        // `160000 commit <sha>\t<path>`.
        if !line.starts_with(GIT_TREE_SUBMODULE_MODE) {
            continue;
        }
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        // `meta` contains the mode, object kind and SHA; `rsplit_once` extracts
        // the SHA, and the following slice keeps at most eight characters.
        let sha = meta
            .rsplit_once(' ')
            .map(|(_, sha)| &sha[..sha.len().min(8)]);
        if let Some(sha) = sha {
            map.insert(path.to_string(), sha.to_string());
        }
    }
    SubmodulePins::Listed(map)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::*;

    #[test]
    fn parse_single_submodule() {
        let content = r#"[submodule "glTF-IBL-Sampler"]
	path = glTF-IBL-Sampler
	url = https://github.com/pcwalton/glTF-IBL-Sampler.git
	branch = lite
"#;
        let entries = parse_gitmodules(content);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "glTF-IBL-Sampler");
        assert_eq!(entries[0].relative_path, "glTF-IBL-Sampler");
        assert_eq!(
            entries[0].url,
            SubmoduleUrl::Declared("https://github.com/pcwalton/glTF-IBL-Sampler.git".to_string())
        );
        assert_eq!(
            entries[0].branch,
            SubmoduleTrackingBranch::Declared("lite".to_string())
        );
    }

    #[test]
    fn parse_multiple_submodules() {
        let content = r#"[submodule "lib-a"]
	path = vendor/lib-a
	url = https://example.com/lib-a.git
[submodule "lib-b"]
	path = vendor/lib-b
	url = https://example.com/lib-b.git
	branch = main
"#;
        let entries = parse_gitmodules(content);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "lib-a");
        assert_eq!(entries[0].relative_path, "vendor/lib-a");
        assert_eq!(entries[1].name, "lib-b");
        assert_eq!(
            entries[1].branch,
            SubmoduleTrackingBranch::Declared("main".to_string())
        );
    }

    #[test]
    fn parse_empty_returns_empty() {
        let entries = parse_gitmodules("");
        assert!(entries.is_empty());
    }

    #[test]
    fn submodule_pins_distinguish_unreadable_from_unborn_parent() {
        let repo = tempfile::tempdir().expect("fixture");
        assert!(
            std::process::Command::new(crate::test_support::git_binary())
                .arg("init")
                .current_dir(repo.path())
                .output()
                .expect("init")
                .status
                .success()
        );
        assert_eq!(
            ls_tree_submodule_commits(repo.path()).for_path("vendor/lib"),
            PinnedCommit::Absent
        );
        std::fs::write(repo.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        assert_eq!(
            ls_tree_submodule_commits(repo.path()).for_path("vendor/lib"),
            PinnedCommit::Unreadable
        );
    }
}
