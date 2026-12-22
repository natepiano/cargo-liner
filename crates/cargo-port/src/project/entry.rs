use std::ops::Deref;
use std::ops::DerefMut;

use super::git;
use super::git::GitRepositoryRoot;
use super::git_repo::GitRepo;
use super::root_item::RootItem;

/// Whether an entry carries repository data.
///
/// `Unassociated` covers an entry outside a Git checkout at construction
/// and a synthetic entry without repository data. A completed probe
/// outside Git stores `Associated` with `RepositoryProbe::NoRepository`.
#[derive(Clone)]
pub(crate) enum EntryRepository {
    Unassociated,
    Associated(Box<GitRepo>),
}

impl EntryRepository {
    pub(crate) fn as_ref(&self) -> Option<&GitRepo> {
        match self {
            Self::Associated(repo) => Some(repo),
            Self::Unassociated => None,
        }
    }

    pub(crate) fn as_mut(&mut self) -> Option<&mut GitRepo> {
        match self {
            Self::Associated(repo) => Some(repo),
            Self::Unassociated => None,
        }
    }

    /// Promote `Unassociated` to an empty `Associated` repository and return it.
    pub(crate) fn associate(&mut self) -> &mut GitRepo {
        match self {
            Self::Associated(repo) => repo,
            Self::Unassociated => {
                *self = Self::Associated(Box::default());
                self.associate()
            },
        }
    }
}

/// A top-level entry in the project list. Wraps a `RootItem` with the
/// repo-level data that belongs to the entire entry (one repo, possibly
/// multiple checkouts).
#[derive(Clone)]
pub(crate) struct ProjectEntry {
    pub root_item: RootItem,
    pub git_repo:  EntryRepository,
}

impl ProjectEntry {
    /// Wrap a `RootItem`, auto-computing whether it lives inside a git
    /// repo. The detection here matches the same `git_repo_root`
    /// probe used elsewhere in the tree.
    pub(crate) fn new(root_item: RootItem) -> Self {
        let git_repo = git_repo_for(&root_item);
        Self {
            root_item,
            git_repo,
        }
    }

    /// Construct with explicit repo data — used when a caller has just
    /// computed `git_repo` (e.g. preserving across refresh).
    pub(crate) const fn with_repo(root_item: RootItem, git_repo: EntryRepository) -> Self {
        Self {
            root_item,
            git_repo,
        }
    }

    #[cfg(test)]
    #[expect(dead_code, reason = "Reserved for later-stage test helpers")]
    pub(crate) fn for_tests(root_item: RootItem) -> Self { Self::new(root_item) }
}

/// `ProjectEntry` derefs transparently to its contained `RootItem` so
/// call sites that only need tree-structure data (paths, names, visibility,
/// ...) don't have to rewrite `entry.foo()` as `entry.root_item.foo()`.
/// Pattern-matching on variants still needs explicit `&entry.root_item`
/// because Deref coercion doesn't apply there — that's fine, those
/// sites already read the tree's structural data.
impl Deref for ProjectEntry {
    type Target = RootItem;

    fn deref(&self) -> &RootItem { &self.root_item }
}

impl DerefMut for ProjectEntry {
    fn deref_mut(&mut self) -> &mut RootItem { &mut self.root_item }
}

fn git_repo_for(item: &RootItem) -> EntryRepository {
    match git::git_repo_root(item.path()) {
        GitRepositoryRoot::NotDetected => EntryRepository::Unassociated,
        GitRepositoryRoot::Detected(_) => EntryRepository::Associated(Box::default()),
    }
}
