//! Find entries that no longer match their Git registration.

use std::cell::OnceCell;
use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use super::birth_mark::BirthMark;
use super::checkout_entry::CheckoutEntry;
use super::checkout_names::LEDGER_DIRECTORY_NAME;
use super::checkout_names::LINKED;
use super::error::LedgerError;
use super::identity::RecordedIdentity;
use super::worktree_context::WorktreeContext;
use crate::ids::WorktreeKind;

/// One registry observation shares this lazy search across linked checkouts.
#[derive(Default)]
pub(crate) struct DisplacedEntries {
    search: Search,
}

#[derive(Default)]
enum Search {
    #[default]
    Pending,
    Ready(Vec<(BirthMark, PathBuf)>),
    Failed,
}

pub(super) enum Recovery {
    NoMatch,
    Candidate(CheckoutEntry),
}

impl DisplacedEntries {
    pub(super) fn find(&mut self, common: &Path, mark: BirthMark) -> Result<Recovery, LedgerError> {
        let parent = common.join(LEDGER_DIRECTORY_NAME).join(LINKED);
        if matches!(self.search, Search::Pending) {
            self.search = Search::Failed;
            self.search = Search::Ready(Self::scan(common, &parent)?);
        }
        let Search::Ready(entries) = &self.search else {
            return Err(conflict(&parent));
        };
        let mut matches = entries.iter().filter(|(saved, _)| *saved == mark);
        let Some((_, path)) = matches.next() else {
            return Ok(Recovery::NoMatch);
        };
        if matches.next().is_some() {
            return Err(conflict(&parent));
        }
        Ok(Recovery::Candidate(CheckoutEntry(path.clone())))
    }

    fn scan(common: &Path, parent: &Path) -> Result<Vec<(BirthMark, PathBuf)>, LedgerError> {
        let failure = |error| LedgerError::io("find the previous checkout entry", parent, error);
        let entries = match fs::read_dir(parent) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(failure(error)),
        };
        let mut displaced = Vec::new();
        for item in entries {
            let item = item.map_err(failure)?;
            if !item.file_type().map_err(failure)?.is_dir() {
                continue;
            }
            let entry = CheckoutEntry(item.path());
            let registration = common.join(LINKED).join(item.file_name());
            let absent = missing(&registration)?;
            match entry.read(WorktreeKind::Linked) {
                Ok(saved) => {
                    if absent || BirthMark::read(&registration, WorktreeKind::Linked)? != saved.mark
                    {
                        displaced.push((saved.mark, entry.0));
                    }
                },
                Err(error) if !absent || error.kind() == ErrorKind::NotFound => {},
                Err(error) => {
                    return Err(LedgerError::io(
                        "read the previous identity",
                        &entry.identity_path(),
                        error,
                    ));
                },
            }
        }
        Ok(displaced)
    }

    /// Preserve a displaced identity before another checkout reuses its entry.
    pub(super) fn protect(&mut self, common: &Path, mark: BirthMark) -> Result<(), LedgerError> {
        let registrations = registrations(common)?;
        let mut owners = owners(&registrations, mark);
        let Some(directory) = owners.next() else {
            return Ok(());
        };
        if owners.next().is_some() {
            return Err(conflict(common));
        }
        let Recovery::Candidate(source) = self.find(common, mark)? else {
            return Err(conflict(directory));
        };
        Self::move_entry(common, directory, mark, &source)
    }

    /// The caller holds the ledger lock. Check both names again before the move.
    pub(super) fn recover(
        common: &Path,
        directory: &Path,
        mark: BirthMark,
        source: &CheckoutEntry,
    ) -> Result<(), LedgerError> {
        let registrations = registrations(common)?;
        let mut owners = owners(&registrations, mark);
        if owners.next() != Some(directory) || owners.next().is_some() {
            return Err(conflict(directory));
        }
        Self::move_entry(common, directory, mark, source)
    }

    fn move_entry(
        common: &Path,
        directory: &Path,
        mark: BirthMark,
        source: &CheckoutEntry,
    ) -> Result<(), LedgerError> {
        let kind = WorktreeKind::Linked;
        let target = CheckoutEntry::new(&common.join(LEDGER_DIRECTORY_NAME), directory, kind);
        if target.read(kind).is_ok_and(|saved| saved.mark == mark) {
            return Ok(());
        }
        let saved = source.read(kind).map_err(LedgerError::io_at(
            "read the previous identity",
            &source.identity_path(),
        ))?;
        let old = common
            .join(LINKED)
            .join(source.0.file_name().ok_or_else(|| conflict(&source.0))?);
        if saved.mark != mark
            || !missing(&old)? && BirthMark::read(&old, kind)? == mark
            || !missing(&target.0)?
            || matches!(RecordedIdentity::git(directory)?, RecordedIdentity::Present(id) if id != saved.id)
        {
            return Err(conflict(&target.0));
        }
        let path = directory.join("gitdir");
        let backlink = fs::read_to_string(&path)
            .map_err(LedgerError::io_at("read the registration backlink", &path))?;
        let git = directory.join(backlink.trim());
        let root = git.parent().ok_or_else(|| conflict(&path))?;
        let context = WorktreeContext::discover(root)?;
        if context.common_git_directory() != common
            || context.administrative_directory() != directory
            || git
                .canonicalize()
                .map_err(LedgerError::io_at("resolve the backlink", &git))?
                != context.repository_root().join(".git")
            || BirthMark::read(directory, kind)? != mark
        {
            return Err(conflict(&target.0));
        }
        // If power loss restores the old name, the next command finds it by the same mark.
        fs::rename(&source.0, &target.0)
            .map_err(LedgerError::io_at("recover the checkout entry", &target.0))
    }

    pub(super) fn sweep(common: &Path) {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let Ok(entries) = fs::read_dir(ledger.join(LINKED)) else {
            return;
        };
        let kind = WorktreeKind::Linked;
        let registered = OnceCell::new();
        for item in entries.flatten() {
            if !item.file_type().is_ok_and(|kind| kind.is_dir())
                || !matches!(
                    missing(&common.join(LINKED).join(item.file_name())),
                    Ok(true)
                )
            {
                continue;
            }
            let orphan = CheckoutEntry(item.path());
            let Ok(saved) = orphan.read(kind) else {
                continue;
            };
            let Ok(registered) = registered.get_or_init(|| registrations(common)) else {
                return;
            };
            let mut owners = owners(registered, saved.mark);
            let obsolete = match (owners.next(), owners.next()) {
                (None, _) => true,
                (Some(owner), None) => CheckoutEntry::new(&ledger, owner, kind)
                    .read(kind)
                    .is_ok_and(|current| current.mark == saved.mark),
                (Some(_), Some(_)) => false,
            };
            if obsolete {
                drop(fs::remove_dir_all(orphan.0));
            }
        }
    }
}

fn conflict(path: &Path) -> LedgerError {
    LedgerError::io(
        "recover the checkout entry",
        path,
        io::Error::other("cannot identify a unique checkout entry"),
    )
}

fn missing(path: &Path) -> Result<bool, LedgerError> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) => Err(LedgerError::io("inspect the registration", path, error)),
    }
}

/// Include prunable registrations when checking uniqueness.
fn registrations(common: &Path) -> Result<Vec<(BirthMark, PathBuf)>, LedgerError> {
    let parent = common.join(LINKED);
    let failure = |error| LedgerError::io("list checkout registrations", &parent, error);
    let entries = match fs::read_dir(&parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(failure(error)),
    };
    let mut matches = Vec::new();
    for item in entries {
        let item = item.map_err(failure)?;
        if item.file_type().map_err(failure)?.is_dir() {
            matches.push((
                BirthMark::read(&item.path(), WorktreeKind::Linked)?,
                item.path(),
            ));
        }
    }
    Ok(matches)
}

fn owners(registrations: &[(BirthMark, PathBuf)], mark: BirthMark) -> impl Iterator<Item = &Path> {
    registrations
        .iter()
        .filter(move |(current, _)| *current == mark)
        .map(|(_, path)| path.as_path())
}
