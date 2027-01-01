//! The ledger files of one checkout.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::fs::File;
use std::io;
use std::io::BufReader;
use std::io::ErrorKind;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;

use rustix::fs::AtFlags;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::openat;
use rustix::fs::unlinkat;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use super::birth_mark::BirthMark;
use super::birth_mark::Registration;
use super::checkout_names;
use super::checkout_names::CHECKOUTS;
use super::checkout_names::IDENTITY;
use super::checkout_names::LINKED;
use super::constants::COORDINATION_RUN_MARKER_ENTRY_PREFIX;
use super::constants::LEDGER_DIRECTORY_NAME;
use super::constants::LEGACY_BASELINE;
use super::constants::WORKTREE_ID_FILE_NAME;
use super::error::LedgerError;
use super::identity::RecordedIdentity;
use super::publication;
use super::worktree_context::WorktreeContext;
use crate::ids::WorktreeId;
use crate::ids::WorktreeKind;

/// The registry resolved this identity at this registration.
#[derive(Clone, Copy)]
pub(crate) struct ResolvedCheckout<'a> {
    pub(crate) context:      &'a WorktreeContext,
    pub(crate) id:           WorktreeId,
    pub(crate) registration: Registration,
}

type RepairFailure = (PathBuf, String);

#[derive(Default)]
pub(crate) struct CheckoutRepairs {
    pub(crate) unregistered: HashSet<WorktreeId>,
    pub(crate) failures:     Vec<RepairFailure>,
}

/// The ledger directory for a checkout.
pub(crate) struct CheckoutEntry(PathBuf);

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CheckoutIdentity {
    id:   WorktreeId,
    mark: BirthMark,
}

fn children(directory: &Path) -> io::Result<impl Iterator<Item = io::Result<fs::DirEntry>>> {
    let items = match fs::read_dir(directory) {
        Ok(items) => Some(items),
        Err(error) if error.kind() == ErrorKind::NotFound && missing(directory) => None,
        Err(error) => return Err(error),
    };
    Ok(items.into_iter().flatten())
}

fn registrations(common: &Path) -> io::Result<HashMap<PathBuf, Registration>> {
    let mut registrations = HashMap::from([(common.to_owned(), Registration::Main)]);
    for item in children(&common.join(LINKED))? {
        let item = item?;
        let directory = item.path();
        let path = directory.join("commondir");
        match item.file_type().and_then(|kind| {
            if kind.is_file() {
                Ok(None)
            } else {
                Registration::linked(&path).map(Some)
            }
        }) {
            Ok(Some(registration)) => {
                registrations.insert(directory, registration);
            },
            Ok(None) => {},
            Err(error)
                if error.kind() == ErrorKind::NotFound
                    && missing(&path)
                    && (directory.is_dir() || missing(&directory)) => {},
            Err(error) => return Err(error),
        }
    }
    Ok(registrations)
}

impl ResolvedCheckout<'_> {
    fn needs_migration(self) -> bool {
        let directory = self.context.administrative_directory();
        directory.join(WORKTREE_ID_FILE_NAME).is_file()
            && matches!(RecordedIdentity::git(directory), Ok(RecordedIdentity::Present(id)) if id == self.id)
            && self.registration.verify(directory).is_ok()
    }

    fn remove_git_identity(self) {
        let directory = self.context.administrative_directory();
        let entry = self.registration.checkout(self.context);
        if self.registration.link_matches(self.context)
            && entry.check_directory().is_ok()
            && entry.read().is_ok_and(|saved| saved == self.expected())
            && let Ok(folder) = self.registration.open_checked(directory)
            && file_at(&folder, WORKTREE_ID_FILE_NAME)
                .and_then(io::read_to_string)
                .is_ok_and(|text| text.trim().parse::<WorktreeId>().ok() == Some(self.id))
            && unlinkat(&folder, WORKTREE_ID_FILE_NAME, AtFlags::empty()).is_ok()
        {
            drop(entry.baseline_path(directory, self.id));
        }
    }

    const fn expected(self) -> CheckoutIdentity {
        CheckoutIdentity {
            id:   self.id,
            mark: self.registration.mark(),
        }
    }
}

pub(super) fn file_at(folder: &File, name: &str) -> io::Result<File> {
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC;
    if name == "commondir" {
        flags |= OFlags::NOFOLLOW;
    }
    Ok(openat(folder, name, flags, Mode::empty())?.into())
}

impl Registration {
    fn link_matches(self, context: &WorktreeContext) -> bool {
        let directory = context.administrative_directory();
        self == Self::Main
            || link_path(&context.ledger_directory(), directory)
                .and_then(fs::read_link)
                .is_ok_and(|path| path == self.entry(Path::new("..")))
    }

    fn install_link(self, ledger: &Path, directory: &Path) -> io::Result<()> {
        let link = link_path(ledger, directory)?;
        let current = Self::linked(&directory.join("commondir"))?;
        if current != self {
            return Err(io::Error::other("the registration changed"));
        }
        let parent = ledger.join(LINKED);
        fs::create_dir_all(&parent)?;
        let temporary = parent.join(format!(".{}.tmp", Uuid::now_v7()));
        symlink(self.entry(Path::new("..")), &temporary)?;
        if let Err(error) = fs::rename(&temporary, link) {
            drop(fs::remove_file(temporary));
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn open_checked(self, directory: &Path) -> io::Result<File> {
        let folder = File::open(directory)?;
        if self != Self::Main {
            let file = file_at(&folder, "commondir")?;
            if Self::from_metadata(&directory.join("commondir"), &file.metadata()?)? != self {
                return Err(io::Error::other(
                    "the registration changed. Run the command again.",
                ));
            }
        }
        Ok(folder)
    }

    pub(crate) fn verify(self, directory: &Path) -> Result<(), LedgerError> {
        if self == Self::Main || Self::read(directory, WorktreeKind::Linked)? == self {
            return Ok(());
        }
        Err(LedgerError::io(
            "verify the checkout registration",
            directory,
            io::Error::other("the registration changed. Run the command again."),
        ))
    }

    pub(crate) fn checkout(self, context: &WorktreeContext) -> CheckoutEntry {
        CheckoutEntry(self.entry(&context.ledger_directory()))
    }

    pub(crate) fn read(directory: &Path, kind: WorktreeKind) -> Result<Self, LedgerError> {
        if kind == WorktreeKind::Main {
            return Ok(Self::Main);
        }
        let path = directory.join("commondir");
        Self::linked(&path).map_err(LedgerError::io_at("read the checkout birth mark", &path))
    }
}

impl CheckoutEntry {
    pub(crate) fn for_context(context: &WorktreeContext) -> Result<Self, LedgerError> {
        let registration =
            Registration::read(context.administrative_directory(), context.worktree_kind())?;
        Self::registered(context.common_git_directory(), registration)
    }

    pub(super) fn registered(
        common: &Path,
        registration: Registration,
    ) -> Result<Self, LedgerError> {
        let entry = Self(registration.entry(&common.join(LEDGER_DIRECTORY_NAME)));
        entry
            .check_directory()
            .map_err(LedgerError::io_at("verify the checkout entry", &entry.0))?;
        Ok(entry)
    }

    pub(crate) fn check_directory(&self) -> io::Result<()> {
        match self.0.symlink_metadata() {
            Ok(metadata) if metadata.is_symlink() => Err(io::Error::other(format!(
                "{} is a symbolic link. Remove the link and restore the real checkout directory from a verified backup.",
                self.0.display()
            ))),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn identity_path(&self) -> PathBuf { self.0.join(IDENTITY) }

    pub(crate) fn baseline(&self, id: WorktreeId) -> PathBuf {
        self.0.join(checkout_names::baseline(id))
    }

    pub(super) fn run_marker(&self, id: WorktreeId) -> PathBuf {
        self.0.join(checkout_names::marker(id))
    }

    pub(super) fn prepare(&self) -> io::Result<()> {
        self.check_directory()?;
        fs::create_dir_all(&self.0)
    }

    fn read(&self) -> io::Result<CheckoutIdentity> {
        let file = File::open(self.identity_path())?;
        Ok(serde_json::from_reader(BufReader::new(file))?)
    }

    pub(super) fn observe(&self, mark: BirthMark) -> Result<RecordedIdentity, LedgerError> {
        let failure =
            |error| LedgerError::io("read the checkout entry", &self.identity_path(), error);
        match self.read() {
            Ok(saved) if saved.mark == mark => Ok(RecordedIdentity::Present(saved.id)),
            Ok(_) => Err(failure(io::Error::other(
                "the birth mark does not match the entry",
            ))),
            Err(error) if error.kind() == ErrorKind::NotFound && missing(&self.identity_path()) => {
                Ok(RecordedIdentity::Absent)
            },
            Err(error) => Err(failure(error)),
        }
    }

    pub(super) fn create(
        context: &WorktreeContext,
        registration: Registration,
    ) -> Result<WorktreeId, LedgerError> {
        let common = context.common_git_directory();
        let directory = context.administrative_directory();
        let entry = Self::registered(common, registration)?;
        registration.verify(directory)?;
        let expected = CheckoutIdentity {
            id:   WorktreeId::new(),
            mark: registration.mark(),
        };
        let publication = entry
            .publish(&expected)
            .and_then(|()| entry.sync_parents(context));
        let published = publication.is_ok();
        if let Err(error) =
            publication.and_then(|()| entry.verify(context, registration, &expected))
        {
            if entry.check_directory().is_ok()
                && (published || entry.read().is_ok_and(|saved| saved == expected))
            {
                drop(fs::remove_file(entry.identity_path()));
            }
            return Err(error);
        }
        if registration != Registration::Main {
            drop(registration.install_link(&context.ledger_directory(), directory));
        }
        Ok(expected.id)
    }

    fn verify(
        &self,
        context: &WorktreeContext,
        registration: Registration,
        expected: &CheckoutIdentity,
    ) -> Result<(), LedgerError> {
        let path = self.identity_path();
        let failure = |error| LedgerError::io("verify the checkout identity", &path, error);
        registration.verify(context.administrative_directory())?;
        self.check_directory().map_err(failure)?;
        if self.read().map_err(failure)? != *expected {
            return Err(failure(io::Error::other("checkout identity changed")));
        }
        Ok(())
    }

    /// The lock covers migration and Git cleanup.
    pub(crate) fn repair_all<'a>(
        common: &Path,
        checkouts: impl Iterator<Item = ResolvedCheckout<'a>>,
        held: impl Fn(WorktreeId) -> bool,
    ) -> Result<CheckoutRepairs, RepairFailure> {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let registrations =
            registrations(common).map_err(|error| (common.join(LINKED), error.to_string()))?;
        let (old, wrong_links) = Self::old_entries(common, &ledger, &registrations)?;
        let mut owners = if old.is_empty() {
            HashMap::new()
        } else {
            Self::git_owners(&registrations)?
        };
        let mut repairs = CheckoutRepairs::default();
        let unregistered = &mut repairs.unregistered;
        let legacy = ledger.join(LINKED);
        let mut legacy_failed = false;
        let failure = |path: &Path, error: io::Error| (path.to_owned(), error.to_string());
        for link in wrong_links {
            if let Err(error) = fs::remove_file(&link) {
                repairs.failures.push(failure(&link, error));
            }
        }
        let mut identities = HashMap::new();
        for source in old {
            if let Err(error) =
                source.sort_files(&ledger, &owners, &held, unregistered, &mut identities)
            {
                legacy_failed |= source.0.starts_with(&legacy);
                repairs.failures.push(failure(&source.0, error));
            }
        }
        let mut pending = Vec::new();
        for checkout in checkouts {
            owners.remove(&checkout.id);
            let directory = checkout.context.administrative_directory();
            let entry = checkout.registration.checkout(checkout.context);
            if registrations.get(directory) != Some(&checkout.registration)
                || entry.check_directory().is_err()
            {
                continue;
            }
            if let Err(error) = entry.sort_current(&ledger, checkout.id, &held, unregistered) {
                repairs.failures.push(failure(&entry.0, error));
                continue;
            }
            if checkout.needs_migration() {
                match entry.migrate(checkout, &held, unregistered) {
                    Ok(()) => pending.push(checkout),
                    Err(error) => repairs.failures.push(entry.migration_failure(&error)),
                }
            } else if directory.join(LEGACY_BASELINE).is_file()
                && matches!(
                    RecordedIdentity::git(directory),
                    Ok(RecordedIdentity::Absent)
                )
                && entry.read().is_ok_and(|saved| saved == checkout.expected())
            {
                drop(entry.baseline_path(directory, checkout.id));
            }
        }
        // Keep the old record until the destination contains a durable identity.
        for (id, sources) in identities {
            let has_legacy = sources.iter().any(|source| source.starts_with(&legacy));
            if let Some(owner) = owners.get(&id) {
                // A prunable registration can have a Git identity without a checkout.
                let entry = Self(owner.entry(&ledger));
                if let Err(error) = entry.sync_owner(id, *owner) {
                    legacy_failed |= has_legacy;
                    repairs.failures.push(failure(&entry.0, error));
                    continue;
                }
            } else if !pending.iter().any(|checkout| checkout.id == id) {
                legacy_failed |= has_legacy;
                continue;
            }
            for source in sources {
                if let Err(error) = fs::remove_dir_all(&source) {
                    legacy_failed |= source.starts_with(&legacy);
                    repairs.failures.push(failure(&source, error));
                }
            }
        }
        for (directory, registration) in registrations {
            let entry = Self(registration.entry(&ledger));
            if registration != Registration::Main
                && entry.check_directory().is_ok()
                && entry.identity_path().is_file()
                && link_path(&ledger, &directory).is_ok_and(|link| missing(&link))
                && let Err(error) = registration.install_link(&ledger, &directory)
            {
                repairs.failures.push(failure(&directory, error));
            }
        }
        if let Err(error) = Self::finish_migrations(common, pending, legacy_failed) {
            repairs.failures.push(error);
        }
        Ok(repairs)
    }

    fn git_owners(
        registrations: &HashMap<PathBuf, Registration>,
    ) -> Result<HashMap<WorktreeId, Registration>, RepairFailure> {
        let mut owners = HashMap::new();
        for (directory, registration) in registrations {
            if let RecordedIdentity::Present(id) = RecordedIdentity::git(directory)
                .map_err(|e| (directory.join(WORKTREE_ID_FILE_NAME), e.to_string()))?
            {
                registration
                    .verify(directory)
                    .map_err(|e| (directory.join("commondir"), e.to_string()))?;
                owners.insert(id, *registration);
            }
        }
        Ok(owners)
    }

    fn old_entries(
        common: &Path,
        ledger: &Path,
        registrations: &HashMap<PathBuf, Registration>,
    ) -> Result<(Vec<Self>, Vec<PathBuf>), RepairFailure> {
        let current: HashSet<_> = registrations.values().map(|r| r.entry(ledger)).collect();
        let mut old = Vec::new();
        let mut wrong_links = Vec::new();
        for folder in [CHECKOUTS, LINKED] {
            let directory = ledger.join(folder);
            let failed = |error: io::Error| (directory.clone(), error.to_string());
            for item in children(&directory).map_err(failed)? {
                let item = item.map_err(failed)?;
                let kind = item.file_type().map_err(failed)?;
                if kind.is_dir() && !current.contains(&item.path()) {
                    old.push(Self(item.path()));
                } else if folder == LINKED && kind.is_symlink() {
                    let target =
                        fs::read_link(item.path()).map_err(|e| (item.path(), e.to_string()))?;
                    if registrations
                        .get(&common.join(LINKED).join(item.file_name()))
                        .is_none_or(|r| r.entry(Path::new("..")) != target)
                    {
                        wrong_links.push(item.path());
                    }
                }
            }
        }
        Ok((old, wrong_links))
    }

    fn sync_owner(&self, id: WorktreeId, owner: Registration) -> io::Result<()> {
        self.check_directory()?;
        let expected = CheckoutIdentity {
            id,
            mark: owner.mark(),
        };
        if missing(&self.identity_path()) {
            return self.publish(&expected).map_err(io::Error::other);
        }
        if self.read()? != expected {
            return Err(io::Error::other("The Git identity has not migrated."));
        }
        publication::sync_existing(&self.0, &self.identity_path()).map_err(io::Error::other)
    }

    fn sort_files(
        &self,
        ledger: &Path,
        owners: &HashMap<WorktreeId, Registration>,
        held: &impl Fn(WorktreeId) -> bool,
        unregistered: &mut HashSet<WorktreeId>,
        identities: &mut HashMap<WorktreeId, Vec<PathBuf>>,
    ) -> io::Result<()> {
        #[derive(Deserialize)]
        struct Owner {
            id: WorktreeId,
        }
        let files = fs::read_dir(&self.0)?.collect::<io::Result<Vec<_>>>()?;
        // Read the record before moving any file from this directory.
        let saved = match files.iter().find(|file| file.file_name() == IDENTITY) {
            Some(file) if file.file_type()?.is_file() => {
                serde_json::from_slice::<Owner>(&fs::read(file.path())?)
                    .ok()
                    .map(|owner| owner.id)
            },
            _ => None,
        };
        let mut keep = false;
        let mut record = None;
        for file in files {
            let name = file.file_name();
            let text = name.to_string_lossy();
            let id = if text == IDENTITY {
                saved
            } else {
                Self::file_owner(&text)
            };
            let Some(id) = id else { continue };
            let target = if let Some(owner) = owners.get(&id) {
                if text == IDENTITY {
                    record = Some(id);
                    continue;
                }
                Self(owner.entry(ledger))
            } else if held(id) {
                unregistered.insert(id);
                Self(ledger.join(CHECKOUTS).join(id.to_string()))
            } else {
                fs::remove_file(file.path())?;
                continue;
            };
            if self.0 == target.0 {
                keep = true;
                continue;
            }
            target.receive(&file.path())?;
        }
        if !keep {
            if let Some(id) = record {
                identities.entry(id).or_default().push(self.0.clone());
            } else {
                fs::remove_dir_all(&self.0)?;
            }
        }
        Ok(())
    }

    fn receive(&self, source: &Path) -> io::Result<()> {
        self.prepare()?;
        let target = self
            .0
            .join(source.file_name().ok_or(ErrorKind::InvalidInput)?);
        if missing(&target) {
            if !source.symlink_metadata()?.is_file() {
                return Err(io::Error::other(format!(
                    "{} must be a file",
                    source.display()
                )));
            }
            return fs::rename(source, target);
        }
        if !target.symlink_metadata()?.is_file() {
            return Err(io::Error::other(format!(
                "{} must be a readable file",
                target.display()
            )));
        }
        fs::read(target)?;
        fs::remove_file(source)
    }

    fn finish_migrations(
        common: &Path,
        pending: Vec<ResolvedCheckout<'_>>,
        legacy_failed: bool,
    ) -> Result<(), RepairFailure> {
        if pending.is_empty() {
            return Ok(());
        }
        let sync = |path: &Path| {
            publication::sync_parent(path).map_err(|error| (path.to_owned(), error.to_string()))
        };
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        if pending.iter().any(|c| c.registration != Registration::Main) {
            sync(&ledger.join(CHECKOUTS))?;
            sync(&ledger.join(LINKED))?;
        }
        sync(&ledger)?;
        sync(common)?;
        for checkout in pending {
            if !legacy_failed || checkout.registration == Registration::Main {
                checkout.remove_git_identity();
            }
        }
        Ok(())
    }

    fn migration_failure(&self, error: &LedgerError) -> RepairFailure {
        let path = match error {
            LedgerError::Io(io) => io.path().unwrap_or(&self.0),
            _ => &self.0,
        };
        (path.to_owned(), error.to_string())
    }

    fn migrate(
        &self,
        checkout: ResolvedCheckout<'_>,
        held: &impl Fn(WorktreeId) -> bool,
        unregistered: &mut HashSet<WorktreeId>,
    ) -> Result<(), LedgerError> {
        let expected = checkout.expected();
        if let RecordedIdentity::Present(id) = self.observe(expected.mark)? {
            if id == expected.id {
                return publication::sync_existing(&self.0, &self.identity_path())
                    .map_err(LedgerError::Io);
            }
            if held(id) {
                let ledger = checkout.context.ledger_directory();
                let archive = Self(ledger.join(CHECKOUTS).join(id.to_string()));
                let old = self.identity_path();
                archive
                    .receive(&old)
                    .map_err(LedgerError::io_at("keep the previous checkout", &old))?;
                unregistered.insert(id);
            }
        }
        self.publish(&expected)
    }

    fn publish(&self, identity: &CheckoutIdentity) -> Result<(), LedgerError> {
        self.prepare()
            .map_err(LedgerError::io_at("create the checkout entry", &self.0))?;
        let path = self.identity_path();
        let temporary = path.with_extension("tmp");
        // Only the lock holder writes this file. Remove a partial write before exclusive creation.
        if !missing(&temporary) {
            fs::remove_file(&temporary).map_err(LedgerError::io_at(
                "remove the unfinished identity",
                &temporary,
            ))?;
        }
        let bytes = serde_json::to_vec(identity).map_err(|error| {
            LedgerError::io("encode the checkout identity", &path, error.into())
        })?;
        publication::replace(&self.0, &path, &temporary, &bytes).map_err(LedgerError::Io)
    }

    fn sync_parents(&self, context: &WorktreeContext) -> Result<(), LedgerError> {
        for parent in self.0.ancestors().skip(1) {
            publication::sync_parent(parent)
                .map_err(LedgerError::io_at("sync the checkout entry parent", parent))?;
            if parent == context.common_git_directory() {
                break;
            }
        }
        Ok(())
    }

    fn sort_current(
        &self,
        ledger: &Path,
        current: WorktreeId,
        held: &impl Fn(WorktreeId) -> bool,
        unregistered: &mut HashSet<WorktreeId>,
    ) -> io::Result<()> {
        for item in children(&self.0)? {
            let file = item?;
            let name = file.file_name();
            let text = name.to_string_lossy();
            if let Some(id) = Self::file_owner(&text) {
                if id == current {
                    continue;
                }
                if held(id) {
                    unregistered.insert(id);
                    Self(ledger.join(CHECKOUTS).join(id.to_string())).receive(&file.path())?;
                    continue;
                }
            } else if !Self::is_baseline(&text) {
                continue;
            }
            fs::remove_file(file.path())?;
        }
        Ok(())
    }

    fn file_owner(name: &str) -> Option<WorktreeId> {
        name.strip_prefix(COORDINATION_RUN_MARKER_ENTRY_PREFIX)
            .or_else(|| name.strip_prefix("bash-")?.strip_suffix(".json"))?
            .parse()
            .ok()
    }

    /// An older program can write a newer comparison. Keep using it if the rename fails.
    pub(crate) fn baseline_path(&self, directory: &Path, id: WorktreeId) -> PathBuf {
        let path = self.baseline(id);
        let old = directory.join(LEGACY_BASELINE);
        if old.is_file()
            && self
                .prepare()
                .and_then(|()| fs::rename(&old, &path))
                .is_err()
            && old.is_file()
        {
            return old;
        }
        path
    }

    pub(crate) fn baselines(&self) -> impl Iterator<Item = PathBuf> {
        self.files_matching(Self::is_baseline)
    }

    fn is_baseline(name: &str) -> bool {
        name.starts_with("bash-") && name.strip_suffix(".json").is_some()
    }

    fn files_matching(&self, matches: impl Fn(&str) -> bool) -> impl Iterator<Item = PathBuf> {
        fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(move |file| matches(&file.file_name().to_string_lossy()))
            .map(|file| file.path())
    }
}

fn link_path(ledger: &Path, directory: &Path) -> io::Result<PathBuf> {
    let name = directory.file_name().ok_or(ErrorKind::InvalidInput)?;
    Ok(ledger.join(LINKED).join(name))
}

fn missing(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    use super::CheckoutEntry;
    use super::Registration;
    use super::WorktreeContext;
    use crate::ids::WorktreeId;
    use crate::ledger::LEGACY_BASELINE;
    use crate::ledger::WORKTREE_ID_FILE_NAME;
    use crate::ledger::identity;
    use crate::ledger::publication::sync_tests;
    use crate::ledger::publication::sync_tests::SyncStep;
    use crate::ledger::test_support;

    #[test]
    fn a_missing_birth_time_names_the_disk_and_registration() {
        let path = std::path::Path::new("/repo/.git/worktrees/lane/commondir");
        assert_eq!(
            Registration::missing_birth(path).to_string(),
            "No birth time for /repo/.git/worktrees/lane/commondir. cargo-berth cannot work on this disk."
        );
    }

    fn assert_repairs(
        result: Result<super::CheckoutRepairs, super::RepairFailure>,
        failed: Option<&std::path::Path>,
    ) {
        let repairs = result.expect("list all checkout entries");
        assert!(repairs.unregistered.is_empty());
        assert_eq!(repairs.failures.len(), usize::from(failed.is_some()));
        if let Some(path) = failed {
            assert_eq!(repairs.failures[0].0, path);
            assert!(!repairs.failures[0].1.is_empty());
        }
    }

    #[test]
    fn shared_sync_failure_keeps_every_git_identity_until_retry() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let common = root.path().canonicalize()?;
        let mut registrations = Vec::new();
        for name in ["first", "second"] {
            let directory = common.join("worktrees").join(name);
            fs::create_dir_all(&directory)?;
            let path = directory.join("commondir");
            fs::write(&path, "../..")?;
            fs::File::open(&path)?.set_modified(std::time::UNIX_EPOCH)?;
            let lane = common.join(name);
            fs::create_dir(&lane)?;
            fs::write(
                lane.join(".git"),
                format!("gitdir: {}", directory.display()),
            )?;
            let context = WorktreeContext::discover(&lane)?;
            let id = WorktreeId::new();
            fs::write(directory.join(WORKTREE_ID_FILE_NAME), id.to_string())?;
            let mark = Registration::linked(&path)?;
            let legacy = CheckoutEntry(context.ledger_directory().join(super::LINKED).join(name));
            legacy.prepare()?;
            fs::write(
                legacy.identity_path(),
                serde_json::to_vec(&super::CheckoutIdentity {
                    id,
                    mark: mark.mark(),
                })?,
            )?;
            registrations.push((context, id, mark));
        }
        let repair = |failed| {
            assert_repairs(
                CheckoutEntry::repair_all(
                    &common,
                    registrations
                        .iter()
                        .map(|(context, id, mark)| super::ResolvedCheckout {
                            context,
                            id: *id,
                            registration: *mark,
                        }),
                    |_| false,
                ),
                failed,
            );
        };
        let parent = common.parent().ok_or("missing parent")?;
        let ((), steps) =
            sync_tests::record(parent, Some(SyncStep::Directory), || repair(Some(&common)));
        assert_eq!(steps, [SyncStep::Directory]);
        for (context, id, mark) in &registrations {
            assert_eq!(
                fs::read_to_string(
                    context
                        .administrative_directory()
                        .join(WORKTREE_ID_FILE_NAME)
                )?,
                id.to_string()
            );
            let entry = mark.checkout(context);
            assert!(mark.link_matches(context));
            let saved = entry.read()?;
            assert_eq!(saved.id, *id);
            assert_eq!(saved.mark, mark.mark());
        }
        let ((), steps) =
            sync_tests::record(&common.join(super::LEDGER_DIRECTORY_NAME), None, || {
                repair(None)
            });
        assert_eq!(steps, [SyncStep::Directory, SyncStep::Directory]);
        for (context, id, _) in &registrations {
            assert!(
                !context
                    .administrative_directory()
                    .join(WORKTREE_ID_FILE_NAME)
                    .try_exists()?
            );
            assert_eq!(identity::read_worktree_identity(context)?, *id);
        }
        Ok(())
    }

    #[test]
    fn repair_keeps_only_the_current_baseline_and_marker() -> Result<(), Box<dyn Error>> {
        let root = test_support::scratch_repository();
        let context = WorktreeContext::discover(root.path())?;
        let entry = CheckoutEntry::for_context(&context)?;
        let (failed, _) = sync_tests::record(&entry.0, Some(SyncStep::Directory), || {
            identity::worktree_identity(&context)
        });
        assert!(failed.is_err());
        assert!(!entry.identity_path().try_exists()?);
        let id = identity::worktree_identity(&context)?.id;
        let admin = context.administrative_directory();
        let git = admin.join(WORKTREE_ID_FILE_NAME);
        assert!(!git.try_exists()?);
        fs::write(&git, id.to_string())?;
        let original = fs::File::open(entry.identity_path())?;
        let repair = |failed| {
            assert_repairs(
                CheckoutEntry::repair_all(
                    context.common_git_directory(),
                    std::iter::once(super::ResolvedCheckout {
                        context: &context,
                        id,
                        registration: Registration::Main,
                    }),
                    |_| false,
                ),
                failed,
            );
        };
        let identity = entry.identity_path();
        let ((), steps) =
            sync_tests::record(&entry.0, Some(SyncStep::File), || repair(Some(&identity)));
        assert_eq!(steps, [SyncStep::File]);
        assert_eq!(fs::read_to_string(&git)?.trim(), id.to_string());
        let ((), steps) = sync_tests::record(&entry.0, Some(SyncStep::Directory), || {
            repair(Some(&entry.0))
        });
        assert_eq!(steps, [SyncStep::File, SyncStep::Directory]);
        assert_eq!(fs::read_to_string(&git)?.trim(), id.to_string());
        let saved = entry.read()?;
        assert_eq!(saved.id, id);
        assert_eq!(saved.mark, Registration::Main.mark());
        let ((), steps) = sync_tests::record(&entry.0, None, || repair(None));
        assert_eq!(steps, [SyncStep::File, SyncStep::Directory]);
        assert!(!git.try_exists()?);

        let ((), steps) = sync_tests::record(&entry.0, None, || repair(None));
        assert_eq!(steps, Vec::<SyncStep>::new());

        assert_eq!(
            entry.identity_path().metadata()?.ino(),
            original.metadata()?.ino()
        );
        let old = WorktreeId::new();
        for checkout in [old, id] {
            fs::write(entry.baseline(checkout), "baseline")?;
            fs::write(entry.run_marker(checkout), "marker")?;
        }
        let legacy = admin.join(LEGACY_BASELINE);
        fs::write(&legacy, "newer")?;
        fs::write(&git, id.to_string())?;
        fs::remove_file(entry.identity_path())?;
        fs::write(entry.identity_path().with_extension("tmp"), "unfinished")?;
        repair(None);
        assert!(!entry.baseline(old).try_exists()?);
        assert!(!entry.run_marker(old).try_exists()?);
        assert_eq!(fs::read_to_string(entry.run_marker(id))?, "marker");
        assert!(!git.try_exists()?);
        assert!(!legacy.try_exists()?);
        assert_eq!(fs::read_to_string(entry.baseline(id))?, "newer");

        // An occupied destination defers the rename without another identity publication.
        fs::remove_file(entry.baseline(id))?;
        fs::create_dir(entry.baseline(id))?;
        fs::write(&legacy, "newer")?;
        let ((), steps) = sync_tests::record(&entry.0, None, || repair(None));
        assert_eq!(steps, Vec::<SyncStep>::new());
        assert_eq!(fs::read_to_string(&legacy)?, "newer");
        fs::remove_dir(entry.baseline(id))?;
        repair(None);
        assert!(!legacy.try_exists()?);
        assert_eq!(fs::read_to_string(entry.baseline(id))?, "newer");

        assert_eq!(identity::read_worktree_identity(&context)?, id);
        assert!(!git.try_exists()?);
        Ok(())
    }
}
