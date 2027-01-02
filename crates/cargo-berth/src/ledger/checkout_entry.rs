//! The ledger files of one checkout.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::fs::DirEntry;
use std::fs::File;
use std::io;
use std::io::BufReader;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result as IoResult;
use std::os::unix;
use std::panic;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::thread;
use std::thread::Builder;

use rustix::fs as unix_fs;
use rustix::fs::AtFlags;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use super::birth_mark::BirthMark;
use super::birth_mark::Registration;
use super::checkout_names;
use super::checkout_names::CHECKOUTS;
use super::checkout_names::COORDINATION_RUN_MARKER_ENTRY_PREFIX;
use super::checkout_names::COORDINATION_RUN_MARKER_FILE_NAME;
use super::checkout_names::IDENTITY;
use super::checkout_names::LEDGER_DIRECTORY_NAME;
use super::checkout_names::LEGACY_BASELINE;
use super::checkout_names::LINKED;
use super::checkout_names::WORKTREE_ID_FILE_NAME;
use super::constants::CONCURRENT_CHECKOUT_MIGRATIONS;
use super::error::LedgerError;
use super::identity::RecordedIdentity;
use super::publication;
#[cfg(test)]
use super::publication::sync_tests;
#[cfg(test)]
use super::publication::sync_tests::MarkerStep;
use super::worktree_context::MarkerRestore;
use super::worktree_context::MarkerUpdate;
use super::worktree_context::WorktreeContext;
use crate::ids::CoordinationRunId;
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

enum MigrationStep {
    Skip,
    Publish,
    SyncExisting,
    MarkerOnly,
    Failed(RepairFailure),
}

struct Migration<'a> {
    checkout: ResolvedCheckout<'a>,
    entry:    CheckoutEntry,
    step:     MigrationStep,
}

impl Migration<'_> {
    fn publish_identities(pending: &mut Vec<Self>, failures: &mut Vec<RepairFailure>) {
        let identities_to_sync = pending
            .iter_mut()
            .filter(|job| {
                matches!(
                    job.step,
                    MigrationStep::Publish | MigrationStep::SyncExisting
                )
            })
            .collect();
        Self::run(identities_to_sync, Self::publish_identity);
        Self::collect_failures(pending, failures);
    }

    fn publish_identity(&self) -> Result<(), LedgerError> {
        match self.step {
            MigrationStep::Publish => self.entry.publish(&self.checkout.expected()),
            MigrationStep::SyncExisting => {
                publication::sync_existing(&self.entry.0, &self.entry.identity_path())
                    .map_err(LedgerError::Io)
            },
            _ => Ok(()),
        }
    }

    fn run(jobs: Vec<&mut Self>, work: impl Fn(&Self) -> Result<(), LedgerError> + Sync) {
        // Only this job can fail. The next pass can retry its file operations.
        let run = |job: &mut Self| {
            job.step = match panic::catch_unwind(AssertUnwindSafe(|| work(job))) {
                Ok(Ok(())) => return,
                Ok(Err(error)) => MigrationStep::Failed(job.entry.migration_failure(&error)),
                Err(_) => MigrationStep::Failed((
                    job.entry.0.clone(),
                    "The checkout migration panicked.".to_owned(),
                )),
            };
        };
        if jobs.len() <= 1 {
            for job in jobs {
                run(job);
            }
            return;
        }
        let count = jobs.len().min(CONCURRENT_CHECKOUT_MIGRATIONS);
        let remaining = Mutex::new(jobs.into_iter());
        let next = || {
            remaining
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .next()
        };
        #[cfg(test)]
        let probe = sync_tests::current();
        let worker = || {
            #[cfg(test)]
            let _restore = sync_tests::install_worker(probe.clone());
            while let Some(job) = next() {
                run(job);
            }
        };
        thread::scope(|scope| {
            // The caller also takes jobs if the system cannot start all the threads.
            for _ in 1..count {
                if Builder::new().spawn_scoped(scope, worker).is_err() {
                    break;
                }
            }
            worker();
        });
    }

    fn collect_failures(jobs: &mut Vec<Self>, failures: &mut Vec<RepairFailure>) {
        // Each worker writes its own slot. Read the slots in checkout order.
        for job in jobs.extract_if(.., |job| matches!(job.step, MigrationStep::Failed(_))) {
            if let MigrationStep::Failed(error) = job.step {
                failures.push(error);
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct CheckoutRepairs {
    pub(crate) duplicates:   HashSet<WorktreeId>,
    pub(crate) blocked:      HashSet<PathBuf>,
    pub(crate) unregistered: HashSet<WorktreeId>,
    pub(crate) failures:     Vec<RepairFailure>,
}

impl CheckoutRepairs {
    fn exclude_blocked(
        &self,
        legacy: &Path,
        registrations: &mut HashMap<PathBuf, Registration>,
        wrong_links: &mut Vec<PathBuf>,
    ) -> HashSet<PathBuf> {
        let mut folders = HashSet::new();
        for directory in &self.blocked {
            if registrations.remove(directory) != Some(Registration::Main)
                && let Some(name) = directory.file_name()
            {
                folders.insert(legacy.join(name));
            }
        }
        wrong_links.retain(|link| !folders.contains(link));
        folders
    }

    pub(crate) fn marker_failure(&mut self, directory: &Path, error: &LedgerError) {
        let path = match error {
            LedgerError::Io(io) => io.path_or(directory),
            _ => directory,
        };
        self.failures.retain(|(existing, _)| existing != path);
        let failure = format!(
            "{error}. Restore access or restore the run marker from a verified backup. \
             Run cargo-berth board again."
        );
        self.failures.push((path.to_owned(), failure));
    }
}

#[derive(Default)]
struct CheckoutOwners {
    git:               HashMap<WorktreeId, Registration>,
    legacy_git:        HashMap<PathBuf, WorktreeId>,
    duplicates:        HashSet<WorktreeId>,
    deferred:          HashSet<WorktreeId>,
    unknown_git_owner: bool,
}

/// The ledger directory for a checkout.
pub(crate) struct CheckoutEntry(PathBuf);

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CheckoutIdentity {
    id:   WorktreeId,
    mark: BirthMark,
}

fn children(directory: &Path) -> IoResult<impl Iterator<Item = IoResult<DirEntry>>> {
    let items = match fs::read_dir(directory) {
        Ok(items) => Some(items),
        Err(error) if error.kind() == ErrorKind::NotFound && missing(directory) => None,
        Err(error) => return Err(error),
    };
    Ok(items.into_iter().flatten())
}

fn registrations(common: &Path) -> IoResult<HashMap<PathBuf, Registration>> {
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

enum MarkerFile {
    Absent,
    Damaged,
    Present(CoordinationRunId, String),
}

fn read_marker_file(path: &Path) -> IoResult<MarkerFile> {
    match path.symlink_metadata() {
        Ok(file) if file.is_file() => {
            let text = fs::read_to_string(path)?;
            Ok(text
                .trim()
                .parse()
                .map_or(MarkerFile::Damaged, |run| MarkerFile::Present(run, text)))
        },
        Ok(_) => Err(Error::other("the run marker must be a regular file")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(MarkerFile::Absent),
        Err(error) => Err(error),
    }
}

impl ResolvedCheckout<'_> {
    fn needs_migration(self) -> bool {
        let directory = self.context.administrative_directory();
        directory.join(WORKTREE_ID_FILE_NAME).is_file()
            && matches!(RecordedIdentity::git(directory), Ok(RecordedIdentity::Present(id)) if id == self.id)
            && self.registration.verify(directory).is_ok()
    }

    // A Git marker can hide an unreadable destination. Check both before a cover replaces it.
    pub(super) fn cover_update(
        self,
        keep: impl Fn(CoordinationRunId) -> bool,
    ) -> Result<MarkerUpdate, LedgerError> {
        let read = |path: &Path| {
            read_marker_file(path).map_err(LedgerError::io_at("read the checkout run marker", path))
        };
        let git = read(&self.context.git_marker())?;
        let entry = read(&self.registration.checkout(self.context).run_marker(self.id))?;
        let selected = match (git, entry) {
            (MarkerFile::Absent, MarkerFile::Absent) => read(&self.context.git_marker())?,
            (MarkerFile::Absent, entry) => entry,
            (git, _) => git,
        };
        Ok(match selected {
            MarkerFile::Absent => MarkerUpdate::Create,
            MarkerFile::Present(run, _) if keep(run) => MarkerUpdate::Stop(MarkerRestore::Changed),
            MarkerFile::Present(..) | MarkerFile::Damaged => MarkerUpdate::Replace,
        })
    }

    /// The ledger lock protects the copy until Git no longer supplies the run.
    fn migrate_marker(
        self,
        entry: &CheckoutEntry,
        active: &impl Fn(WorktreeId, CoordinationRunId) -> bool,
        can_migrate: bool,
    ) -> Result<(), LedgerError> {
        let git = self.context.git_marker();
        let failure = |error| LedgerError::io("move the Git run marker", &git, error);
        let MarkerFile::Present(run, text) = read_marker_file(&git).map_err(failure)? else {
            return Ok(());
        };
        if !active(self.id, run) {
            return Ok(());
        }
        let directory = self.context.administrative_directory();
        if let RecordedIdentity::Present(id) = RecordedIdentity::git(directory)?
            && id != self.id
        {
            return Err(failure(Error::other("the Git identity changed")));
        }
        let path = entry.run_marker(self.id);
        let saved = read_marker_file(&path)
            .map_err(LedgerError::io_at("read the entry run marker", &path))?;
        if let MarkerFile::Present(other, _) = &saved
            && *other != run
            && active(self.id, *other)
        {
            return Err(failure(Error::other(format!(
                "Git selects active run {run}. {} names active run {other}. \
                 Verify which run owns the work. Use the locked selection in Return to install 27.",
                path.display()
            ))));
        }
        if !can_migrate || !self.registration.link_matches(self.context) {
            return Ok(());
        }
        entry.verify(self.context, self.registration, &self.expected())?;
        if matches!(&saved, MarkerFile::Present(_, value) if value.trim() == text.trim()) {
            publication::sync_existing(&entry.0, &path).map_err(LedgerError::Io)?;
        } else {
            self.context.copy_marker(entry, self.id, run)?;
        }
        let copy = fs::read_to_string(&path)
            .map_err(LedgerError::io_at("verify the entry run marker", &path))?;
        if copy.trim() != text.trim() {
            return Err(failure(Error::other("the entry run changed")));
        }
        let folder = self.registration.open_checked(directory).map_err(failure)?;
        let name = COORDINATION_RUN_MARKER_FILE_NAME;
        let current = file_at(&folder, name)
            .and_then(io::read_to_string)
            .map_err(failure)?;
        if current != text {
            return Err(failure(Error::other("the Git run changed")));
        }
        self.remove_git_marker(&folder, entry, run)
    }

    /// A quick claim can precede the first complete pass over install 27 files.
    pub(super) fn prepare_publication(self, entry: &CheckoutEntry) -> Result<(), LedgerError> {
        let directory = self.context.administrative_directory();
        if let RecordedIdentity::Present(id) = RecordedIdentity::git(directory)? {
            if id != self.id {
                return Err(LedgerError::io(
                    "verify the Git identity",
                    directory,
                    Error::other("the Git identity changed"),
                ));
            }
            self.registration.verify(directory)?;
            let expected = self.expected();
            match entry.observe(expected.mark)? {
                RecordedIdentity::Absent => entry.publish(&expected)?,
                RecordedIdentity::Present(_) => {
                    publication::sync_existing(&entry.0, &entry.identity_path())
                        .map_err(LedgerError::Io)?;
                },
            }
            entry.verify(self.context, self.registration, &expected)?;
            entry.sync_parents(self.context)?;
        } else if !missing(&self.context.git_marker()) {
            entry.verify(self.context, self.registration, &self.expected())?;
        }
        Ok(())
    }

    pub(super) fn finish_publication(
        self,
        entry: &CheckoutEntry,
        run: CoordinationRunId,
        decide: impl FnOnce(Self) -> MarkerUpdate,
    ) -> Result<(), LedgerError> {
        let linked = self.registration.ensure_link(self.context);
        let path = self.context.git_marker();
        if linked && missing(&path) {
            return Ok(());
        }
        let directory = self.context.administrative_directory();
        let folder = self
            .registration
            .open_checked(directory)
            .map_err(LedgerError::io_at("verify the Git directory", directory))?;
        if let MarkerUpdate::Stop(_) = decide(self) {
            return Ok(());
        }
        if linked {
            return self.remove_git_marker(&folder, entry, run);
        }
        // Install 27 cannot see the entry. Keep its first choice current.
        publication::replace_in_folder(&folder, COORDINATION_RUN_MARKER_FILE_NAME, run)
            .map_err(LedgerError::io_at("publish the Git run marker", &path))
    }

    fn remove_git_marker(
        self,
        folder: &File,
        entry: &CheckoutEntry,
        run: CoordinationRunId,
    ) -> Result<(), LedgerError> {
        let git = self.context.git_marker();
        #[cfg(test)]
        sync_tests::removal(&git).map_err(LedgerError::io_at("remove the Git run marker", &git))?;
        unix_fs::unlinkat(folder, COORDINATION_RUN_MARKER_FILE_NAME, AtFlags::empty())
            .map_err(|error| LedgerError::io("remove the Git run marker", &git, error.into()))?;
        publication::sync_open_directory(folder, &git).map_err(LedgerError::io_at(
            "sync the Git directory",
            self.context.administrative_directory(),
        ))?;
        #[cfg(test)]
        sync_tests::marker_step(MarkerStep::GitRemoval);
        // Install 27 can remove the entry after its Git write. Never replace a newer entry.
        let path = entry.run_marker(self.id);
        match path.symlink_metadata() {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.context.create_missing_marker(entry, self.id, run)
            },
            Err(error) => Err(LedgerError::io("verify the entry run marker", &path, error)),
        }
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
            && unix_fs::unlinkat(&folder, WORKTREE_ID_FILE_NAME, AtFlags::empty()).is_ok()
        {
            #[cfg(test)]
            assert!(sync_tests::removal(&directory.join(WORKTREE_ID_FILE_NAME)).is_ok());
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

pub(super) fn file_at(folder: &File, name: &str) -> IoResult<File> {
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC;
    if name == "commondir" || name == COORDINATION_RUN_MARKER_FILE_NAME {
        flags |= OFlags::NOFOLLOW;
    }
    Ok(unix_fs::openat(folder, name, flags, Mode::empty())?.into())
}

impl Registration {
    fn link_matches(self, context: &WorktreeContext) -> bool {
        let directory = context.administrative_directory();
        self == Self::Main
            || link_path(&context.ledger_directory(), directory)
                .and_then(fs::read_link)
                .is_ok_and(|path| path == self.entry(Path::new("..")))
    }

    fn ensure_link(self, context: &WorktreeContext) -> bool {
        if self == Self::Main {
            return true;
        }
        let directory = context.administrative_directory();
        let ledger = context.ledger_directory();
        let Ok(link) = link_path(&ledger, directory) else {
            return false;
        };
        match fs::read_link(link) {
            Ok(target) => target == self.entry(Path::new("..")),
            Err(error) if error.kind() == ErrorKind::NotFound => self
                .install_link(&ledger, directory)
                .and_then(|()| publication::sync_parent(&ledger.join(LINKED)))
                .and_then(|()| publication::sync_parent(&ledger))
                .is_ok(),
            Err(_) => false,
        }
    }

    fn install_link(self, ledger: &Path, directory: &Path) -> IoResult<()> {
        let link = link_path(ledger, directory)?;
        if link
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Err(Error::other("a file blocks the checkout link"));
        }
        let current = Self::linked(&directory.join("commondir"))?;
        if current != self {
            return Err(io::Error::other("the registration changed"));
        }
        let parent = ledger.join(LINKED);
        fs::create_dir_all(&parent)?;
        let temporary = parent.join(format!(".{}.tmp", Uuid::now_v7()));
        unix::fs::symlink(self.entry(Path::new("..")), &temporary)?;
        if let Err(error) = fs::rename(&temporary, link) {
            drop(fs::remove_file(temporary));
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn open_checked(self, directory: &Path) -> IoResult<File> {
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

    pub(crate) fn check_directory(&self) -> IoResult<()> {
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

    pub(super) fn directory(&self) -> &Path { &self.0 }

    pub(super) fn prepare(&self) -> IoResult<()> {
        self.check_directory()?;
        fs::create_dir_all(&self.0)
    }

    fn read(&self) -> IoResult<CheckoutIdentity> {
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
        active: impl Fn(WorktreeId, CoordinationRunId) -> bool + Sync,
    ) -> Result<CheckoutRepairs, RepairFailure> {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let mut registrations =
            registrations(common).map_err(|error| (common.join(LINKED), error.to_string()))?;
        let (mut old, mut wrong_links) = Self::old_entries(common, &ledger, &registrations)?;
        let checkouts: Vec<_> = checkouts.collect();
        let mut repairs = CheckoutRepairs::default();
        let mut owners = Self::git_owners(
            &ledger,
            &registrations,
            &checkouts,
            !old.is_empty(),
            &mut repairs,
        );
        let legacy = ledger.join(LINKED);
        let blocked = repairs.exclude_blocked(&legacy, &mut registrations, &mut wrong_links);
        // A missing owner could still need any file in an old directory.
        let mut legacy_failed = owners.unknown_git_owner && !old.is_empty();
        let failure = |path: &Path, error: Error| (path.to_owned(), error.to_string());
        for link in wrong_links {
            if let Err(error) = fs::remove_file(&link) {
                repairs.failures.push(failure(&link, error));
            }
        }
        let mut identities = HashMap::new();
        if owners.unknown_git_owner {
            old.clear();
        }
        for source in old {
            if let Err(error) = source.sort_files(
                &ledger,
                &mut owners,
                &held,
                &mut repairs,
                &mut identities,
                blocked.contains(&source.0),
            ) {
                legacy_failed |= source.0.starts_with(&legacy);
                repairs.failures.push(error);
            }
        }
        let unregistered = &mut repairs.unregistered;
        let mut pending = Vec::new();
        let mut seen_directories = HashSet::new();
        for checkout in checkouts {
            let directory = checkout.context.administrative_directory();
            if owners.duplicates.contains(&checkout.id)
                || registrations.get(directory) != Some(&checkout.registration)
            {
                continue;
            }
            // Repeated rows share one Git directory and must use one migration decision.
            if !seen_directories.insert(directory) {
                continue;
            }
            owners.git.remove(&checkout.id);
            let entry = checkout.registration.checkout(checkout.context);
            let step = entry
                .plan_migration(&ledger, checkout, &owners.duplicates, &held, unregistered)
                .unwrap_or_else(MigrationStep::Failed);
            if !matches!(step, MigrationStep::Skip) {
                pending.push(Migration {
                    checkout,
                    entry,
                    step,
                });
            }
        }
        Migration::publish_identities(&mut pending, &mut repairs.failures);
        Self::finish_sources(
            &ledger,
            &owners,
            identities,
            &pending,
            &mut legacy_failed,
            &mut repairs.failures,
        );
        Self::restore_links(&ledger, registrations, &mut repairs.failures);
        if let Err(error) = Self::finish_migrations(
            common,
            &mut pending,
            legacy_failed,
            &owners.deferred,
            &active,
            &mut repairs.failures,
        ) {
            repairs.failures.push(error);
        }
        repairs.duplicates = owners.duplicates;
        Ok(repairs)
    }

    fn finish_sources(
        ledger: &Path,
        owners: &CheckoutOwners,
        identities: HashMap<WorktreeId, Vec<PathBuf>>,
        pending: &[Migration<'_>],
        legacy_failed: &mut bool,
        failures: &mut Vec<RepairFailure>,
    ) {
        let legacy = ledger.join(LINKED);
        let failure = |path: &Path, error: Error| (path.to_owned(), error.to_string());
        // Keep the old record until the destination contains a durable identity.
        for (id, sources) in identities {
            let has_legacy = sources.iter().any(|source| source.starts_with(&legacy));
            if let Some(owner) = owners.git.get(&id) {
                // A prunable registration can have a Git identity without a checkout.
                let entry = Self(owner.entry(ledger));
                if let Err(error) = entry.sync_owner(id, *owner) {
                    *legacy_failed |= has_legacy;
                    failures.push(failure(&entry.0, error));
                    continue;
                }
            } else if !pending.iter().any(|job| job.checkout.id == id) {
                *legacy_failed |= has_legacy;
                continue;
            }
            for source in sources {
                if let Err(error) = fs::remove_dir_all(&source) {
                    *legacy_failed |= source.starts_with(&legacy);
                    failures.push(failure(&source, error));
                }
            }
        }
    }

    fn restore_links(
        ledger: &Path,
        registrations: HashMap<PathBuf, Registration>,
        failures: &mut Vec<RepairFailure>,
    ) {
        for (directory, registration) in registrations {
            if registration == Registration::Main {
                continue;
            }
            let Ok(link) = link_path(ledger, &directory) else {
                continue;
            };
            let entry = Self(registration.entry(ledger));
            match link.symlink_metadata() {
                Ok(metadata) if metadata.is_file() => {
                    let step = "A file blocks the checkout link. Save the file elsewhere. \
                                Run cargo-berth board again.";
                    failures.push((link, String::from(step)));
                    continue;
                },
                Err(error) if error.kind() == ErrorKind::NotFound => {},
                _ => continue,
            }
            if entry.check_directory().is_ok()
                && entry.identity_path().is_file()
                && let Err(error) = registration.install_link(ledger, &directory)
            {
                failures.push((link, error.to_string()));
            }
        }
    }

    fn git_owners(
        ledger: &Path,
        registrations: &HashMap<PathBuf, Registration>,
        checkouts: &[ResolvedCheckout<'_>],
        has_old: bool,
        repairs: &mut CheckoutRepairs,
    ) -> CheckoutOwners {
        let resolved: HashMap<_, _> = checkouts
            .iter()
            .map(|c| (c.context.administrative_directory(), c))
            .collect();
        let mut owners = CheckoutOwners::default();
        let mut first = HashMap::new();
        let mut duplicates = HashMap::<WorktreeId, Vec<(&Path, Registration)>>::new();
        for (directory, registration) in registrations {
            let git = directory.join(WORKTREE_ID_FILE_NAME);
            let saved = resolved
                .get(directory.as_path())
                .filter(|c| c.registration == *registration);
            let identity = if has_old || !missing(&git) {
                RecordedIdentity::git(directory).map_err(|error| (git, error.to_string()))
            } else {
                Ok(RecordedIdentity::Absent)
            };
            let from_git = !matches!(&identity, Ok(RecordedIdentity::Absent));
            let owner = identity.and_then(|identity| {
                if let RecordedIdentity::Present(id) = identity {
                    if has_old {
                        registration
                            .verify(directory)
                            .map_err(|e| (directory.join("commondir"), e.to_string()))?;
                    }
                    if saved.is_none() {
                        let entry = Self(registration.entry(ledger));
                        if let Err(error) = entry.check_directory() {
                            repairs.failures.push((entry.0, error.to_string()));
                            repairs.blocked.insert(directory.clone());
                        }
                    }
                    if has_old
                        && *registration != Registration::Main
                        && let Ok(path) = link_path(ledger, directory)
                    {
                        owners.legacy_git.insert(path, id);
                    }
                    owners.git.insert(id, *registration);
                    return Ok(RecordedIdentity::Present(id));
                }
                if let Some(checkout) = saved {
                    return Ok(RecordedIdentity::Present(checkout.id));
                }
                // A prunable registration can have an entry without a live checkout.
                let entry = Self(registration.entry(ledger));
                entry
                    .check_directory()
                    .map_err(|e| (entry.0.clone(), e.to_string()))?;
                entry
                    .observe(registration.mark())
                    .map_err(|e| (entry.identity_path(), e.to_string()))
            });
            let id = match owner {
                Ok(RecordedIdentity::Present(id)) => id,
                Ok(RecordedIdentity::Absent) => continue,
                Err((path, error)) => {
                    owners.unknown_git_owner |= from_git;
                    repairs.blocked.insert(directory.clone());
                    let step = "Restore access or recover the identity from a verified backup. \
                                Run cargo-berth board again.";
                    repairs.failures.push((path, format!("{error}. {step}")));
                    continue;
                },
            };
            let current = (directory.as_path(), *registration);
            if let Some(previous) = first.insert(id, current) {
                duplicates
                    .entry(id)
                    .or_insert_with(|| vec![previous])
                    .push(current);
                owners.git.remove(&id);
                owners.duplicates.insert(id);
            }
        }
        for (id, mut copies) in duplicates {
            copies.sort_by_key(|(directory, _)| *directory);
            repairs
                .blocked
                .extend(copies.iter().map(|(path, _)| path.to_path_buf()));
            repairs
                .failures
                .push(Self::duplicate_failure(ledger, id, &copies));
        }
        owners
    }

    fn duplicate_failure(
        ledger: &Path,
        id: WorktreeId,
        copies: &[(&Path, Registration)],
    ) -> RepairFailure {
        let mut files = Vec::new();
        let mut first_identity = None;
        for (directory, registration) in copies {
            let git = directory.join(WORKTREE_ID_FILE_NAME);
            let entry = Self(registration.entry(ledger));
            let saved = entry
                .check_directory()
                .map_err(LedgerError::io_at("verify the checkout entry", &entry.0))
                .and_then(|()| entry.observe(registration.mark()));
            let records = [
                (git, RecordedIdentity::git(directory)),
                (entry.identity_path(), saved),
            ];
            for (path, record) in records {
                match record {
                    Ok(RecordedIdentity::Absent) => {},
                    Ok(RecordedIdentity::Present(found)) if found == id => {
                        files.push(format!(
                            "Remove {} only if it belongs to the copy.",
                            path.display()
                        ));
                        first_identity.get_or_insert(path);
                    },
                    Ok(RecordedIdentity::Present(found)) => {
                        files.push(format!("Keep {}. It holds ID {found}.", path.display()));
                    },
                    Err(error) => files.push(format!("Keep {}. {error}.", path.display())),
                }
            }
        }
        let path = first_identity.unwrap_or_else(|| ledger.to_owned());
        let failure = format!(
            "These registrations share checkout ID {id}. Identify the copy. \
             In its Git directory only, remove {COORDINATION_RUN_MARKER_FILE_NAME} \
             and {LEGACY_BASELINE} if present. {} Run cargo-berth board in the copy.",
            files.join(" ")
        );
        (path, failure)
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
            let failed = |error: Error| (directory.clone(), error.to_string());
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

    fn sync_owner(&self, id: WorktreeId, owner: Registration) -> IoResult<()> {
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

    fn source_owner(
        &self,
        file: &DirEntry,
        owners: &CheckoutOwners,
    ) -> Result<WorktreeId, RepairFailure> {
        let failure = |error: Error| {
            let message = format!(
                "Cannot read {}. {error}. Compare this folder with the open reservations on the board. \
                 Remove the folder only when no reservation needs it.",
                file.path().display()
            );
            (self.0.clone(), message)
        };
        // Removing a directory at identity.json could destroy unrelated files.
        if !file.file_type().map_err(failure)?.is_file() {
            return Err(failure(Error::other(
                "identity.json must be a regular file",
            )));
        }
        match self.read() {
            Ok(owner) => Ok(owner.id),
            Err(error) => owners
                .legacy_git
                .get(&self.0)
                .copied()
                .filter(|id| !owners.duplicates.contains(id))
                .ok_or_else(|| failure(error)),
        }
    }

    fn sort_files(
        &self,
        ledger: &Path,
        owners: &mut CheckoutOwners,
        held: &impl Fn(WorktreeId) -> bool,
        repairs: &mut CheckoutRepairs,
        identities: &mut HashMap<WorktreeId, Vec<PathBuf>>,
        blocked: bool,
    ) -> Result<(), RepairFailure> {
        let failure = |error: Error| (self.0.clone(), error.to_string());
        let files = fs::read_dir(&self.0)
            .and_then(Iterator::collect::<IoResult<Vec<_>>>)
            .map_err(failure)?;
        // A damaged record can hide another checkout's only marker or baseline.
        let saved = files
            .iter()
            .find(|file| file.file_name() == IDENTITY)
            .map(|file| self.source_owner(file, owners))
            .transpose();
        let (saved, blocked) = match saved {
            Ok(id) => (id, blocked),
            Err(error) => {
                repairs.failures.push(error);
                (None, true)
            },
        };
        let mut keep = blocked;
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
            // An exchanged directory can hold another checkout's only marker or baseline.
            if blocked {
                owners.deferred.insert(id);
                continue;
            }
            if owners.duplicates.contains(&id) {
                keep = true;
                continue;
            }
            let target = if let Some(owner) = owners.git.get(&id) {
                if text == IDENTITY {
                    record = Some(id);
                    continue;
                }
                Self(owner.entry(ledger))
            } else if held(id) {
                repairs.unregistered.insert(id);
                Self(ledger.join(CHECKOUTS).join(id.to_string()))
            } else {
                fs::remove_file(file.path()).map_err(failure)?;
                continue;
            };
            if self.0 == target.0 {
                keep = true;
                continue;
            }
            target.receive(&file.path()).map_err(failure)?;
        }
        if !keep {
            if let Some(id) = record {
                identities.entry(id).or_default().push(self.0.clone());
            } else {
                fs::remove_dir_all(&self.0).map_err(failure)?;
            }
        }
        Ok(())
    }

    fn receive(&self, source: &Path) -> IoResult<()> {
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
            // A held check can create the destination after the absence check.
            fs::hard_link(source, &target)?;
            return fs::remove_file(source);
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
        pending: &mut Vec<Migration<'_>>,
        legacy_failed: bool,
        deferred: &HashSet<WorktreeId>,
        active: &(impl Fn(WorktreeId, CoordinationRunId) -> bool + Sync),
        failures: &mut Vec<RepairFailure>,
    ) -> Result<(), RepairFailure> {
        if pending.is_empty() {
            return Ok(());
        }
        let sync = |path: &Path| {
            publication::sync_parent(path).map_err(|error| (path.to_owned(), error.to_string()))
        };
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        if pending
            .iter()
            .any(|job| job.checkout.registration != Registration::Main)
        {
            sync(&ledger.join(CHECKOUTS))?;
            sync(&ledger.join(LINKED))?;
        }
        sync(&ledger)?;
        sync(common)?;
        Migration::run(pending.iter_mut().collect(), |job| {
            let checkout = job.checkout;
            // A deferred folder can hold another active run that needs the entry marker.
            let can_migrate = (!legacy_failed || checkout.registration == Registration::Main)
                && !deferred.contains(&checkout.id);
            checkout.migrate_marker(&job.entry, active, can_migrate)?;
            // Keep the old identity while Git still selects a different active run.
            if can_migrate && missing(&checkout.context.git_marker()) {
                checkout.remove_git_identity();
            }
            Ok(())
        });
        Migration::collect_failures(pending, failures);
        Ok(())
    }

    fn migration_failure(&self, error: &LedgerError) -> RepairFailure {
        let path = match error {
            LedgerError::Io(io) => io.path_or(&self.0),
            _ => &self.0,
        };
        (path.to_owned(), error.to_string())
    }

    fn plan_migration(
        &self,
        ledger: &Path,
        checkout: ResolvedCheckout<'_>,
        duplicates: &HashSet<WorktreeId>,
        held: &impl Fn(WorktreeId) -> bool,
        unregistered: &mut HashSet<WorktreeId>,
    ) -> Result<MigrationStep, RepairFailure> {
        let failure = |error: Error| (self.0.clone(), error.to_string());
        self.check_directory().map_err(failure)?;
        self.sort_current(ledger, checkout.id, duplicates, held, unregistered)
            .map_err(failure)?;
        self.prepare_migration(checkout, duplicates, held, unregistered)
            .map_err(|error| self.migration_failure(&error))
    }

    /// Move shared archive files before any worker publishes an identity.
    fn prepare_migration(
        &self,
        checkout: ResolvedCheckout<'_>,
        duplicates: &HashSet<WorktreeId>,
        held: &impl Fn(WorktreeId) -> bool,
        unregistered: &mut HashSet<WorktreeId>,
    ) -> Result<MigrationStep, LedgerError> {
        if !checkout.needs_migration() {
            let directory = checkout.context.administrative_directory();
            if directory.join(LEGACY_BASELINE).is_file()
                && matches!(
                    RecordedIdentity::git(directory),
                    Ok(RecordedIdentity::Absent)
                )
                && self.read().is_ok_and(|saved| saved == checkout.expected())
            {
                drop(self.baseline_path(directory, checkout.id));
            }
            return Ok(if checkout.context.git_marker().is_file() {
                MigrationStep::MarkerOnly
            } else {
                MigrationStep::Skip
            });
        }
        let expected = checkout.expected();
        if let RecordedIdentity::Present(id) = self.observe(expected.mark)? {
            if id == expected.id {
                return Ok(MigrationStep::SyncExisting);
            }
            if duplicates.contains(&id) {
                return Ok(MigrationStep::Skip);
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
        Ok(MigrationStep::Publish)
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
        duplicates: &HashSet<WorktreeId>,
        held: &impl Fn(WorktreeId) -> bool,
        unregistered: &mut HashSet<WorktreeId>,
    ) -> IoResult<()> {
        for item in children(&self.0)? {
            let file = item?;
            let name = file.file_name();
            let text = name.to_string_lossy();
            if let Some(id) = Self::file_owner(&text) {
                if id == current || duplicates.contains(&id) {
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

fn link_path(ledger: &Path, directory: &Path) -> IoResult<PathBuf> {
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
    use std::fs::File;
    use std::io;
    use std::io::ErrorKind;
    use std::mem;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::sync::Condvar;
    use std::sync::Mutex;
    use std::sync::PoisonError;
    use std::sync::mpsc;
    use std::time::Duration;
    use std::time::Instant;
    use std::time::UNIX_EPOCH;

    use super::CheckoutEntry;
    use super::Migration;
    use super::MigrationStep;
    use super::Registration;
    use super::ResolvedCheckout;
    use super::WorktreeContext;
    use crate::ids::CoordinationRunId;
    use crate::ids::ProjectionGeneration;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger::JournalEvent;
    use crate::ledger::JournalOperation;
    use crate::ledger::JournalRelease;
    use crate::ledger::LEGACY_BASELINE;
    use crate::ledger::MarkerObservation;
    use crate::ledger::MarkerRestore;
    use crate::ledger::WORKTREE_ID_FILE_NAME;
    use crate::ledger::constants::CONCURRENT_CHECKOUT_MIGRATIONS;
    use crate::ledger::constants::REPO_INSTANCE_ID_FILE_NAME;
    use crate::ledger::identity;
    use crate::ledger::publication::sync_tests;
    use crate::ledger::publication::sync_tests::MarkerStep;
    use crate::ledger::publication::sync_tests::SyncStep;
    use crate::ledger::test_support;
    use crate::ledger::test_support::REGISTRATION_TIME;
    use crate::reservation::ReleaseDisposition;

    #[test]
    fn a_missing_birth_time_names_the_disk_and_registration() -> Result<(), Box<dyn Error>> {
        let path = Path::new("/repo/.git/worktrees/lane/commondir");
        for created in [
            Err(ErrorKind::Unsupported.into()),
            Ok(UNIX_EPOCH),
            Ok(UNIX_EPOCH - Duration::from_secs(1)),
        ] {
            let Err(error) = Registration::birth_time(path, &created) else {
                return Err("accepted an invalid birth time".into());
            };
            assert_eq!(error.kind(), ErrorKind::Unsupported);
            assert_eq!(
                error.to_string(),
                "No birth time for /repo/.git/worktrees/lane/commondir. cargo-berth cannot work on this disk."
            );
        }
        Ok(())
    }

    fn assert_repairs(repairs: &super::CheckoutRepairs, failed: Option<&Path>) {
        assert!(repairs.unregistered.is_empty());
        assert_eq!(repairs.failures.len(), usize::from(failed.is_some()));
        if let Some(path) = failed {
            assert_eq!(repairs.failures[0].0, path);
            assert_ne!(repairs.failures[0].1, "");
        }
    }

    #[test]
    fn migration_retries_each_failed_sync() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let journal = include_str!("../../tests/fixtures/reader_compat/journal.ndjson");
        let claim: JournalEvent = serde_json::from_str(journal.lines().next().ok_or("no claim")?)?;
        let id = claim.actor.worktree;
        let old = claim.actor.run;
        let (context, git, marker) = WorktreeContext::for_cover_test(root.path(), id)?;
        fs::write(
            context.ledger_directory().join(REPO_INSTANCE_ID_FILE_NAME),
            claim.actor.repository.to_string(),
        )?;
        let entry = CheckoutEntry::for_context(&context)?;
        let checkout = ResolvedCheckout {
            context: &context,
            id,
            registration: Registration::Main,
        };
        entry.publish(&checkout.expected())?;
        let other = CoordinationRunId::new();
        let next = CoordinationRunId::new();
        let mut records = serde_json::to_string(&claim)?;
        for (generation, run, path) in [(2, other, "other.txt"), (3, next, "next.txt")] {
            let mut actor = claim.actor.clone();
            actor.run = run;
            let mut operation = serde_json::to_value(&claim.operation)?;
            operation["reservation_id"] = serde_json::to_value(ReservationId::new())?;
            operation["scopes"][0]["path"] = path.into();
            let event = JournalEvent::for_operation(
                actor,
                ProjectionGeneration::from(generation),
                serde_json::from_value(operation)?,
            );
            records.push('\n');
            records.push_str(&serde_json::to_string(&event)?);
        }
        records.push('\n');
        fs::write(context.journal_path(), &records)?;
        fs::write(&git, old.to_string())?;
        assert_eq!(
            context.restore_marker_if_current(id, other, context.observe_marker(id))?,
            MarkerRestore::OtherGitRun
        );
        check_selection_syncs(checkout, &entry, old, other, next)?;
        fs::write(&git, old.to_string())?;
        let removed = marker.clone();
        sync_tests::at_marker_step(
            MarkerStep::GitRemoval,
            move || assert!(fs::remove_file(removed).is_ok()),
            || context.publish_coordination_run_marker(id, next),
        )?;
        assert!(!git.try_exists()?);
        assert_eq!(fs::read_to_string(&marker)?.trim(), next.to_string());
        let JournalOperation::Claim { reservation_id, .. } = claim.operation else {
            return Err("missing original claim".into());
        };
        let release = JournalEvent::for_operation(
            claim.actor,
            ProjectionGeneration::from(4),
            JournalOperation::Release {
                reservation_id,
                release: JournalRelease::new(
                    ReleaseDisposition::Abandoned("finished".parse()?),
                    None,
                ),
            },
        );
        records.push_str(&serde_json::to_string(&release)?);
        records.push('\n');
        fs::write(context.journal_path(), records)?;
        fs::write(&marker, other.to_string())?;
        fs::write(&git, old.to_string())?;
        let (result, steps) = sync_tests::record(
            context.administrative_directory(),
            Some(SyncStep::Directory),
            || context.publish_coordination_run_marker(id, other),
        );
        assert!(result.is_err());
        assert_eq!(steps, [SyncStep::Directory]);
        assert_eq!(fs::read_to_string(marker)?.trim(), other.to_string());
        Ok(())
    }

    fn check_selection_syncs(
        checkout: ResolvedCheckout<'_>,
        entry: &CheckoutEntry,
        old: CoordinationRunId,
        other: CoordinationRunId,
        next: CoordinationRunId,
    ) -> Result<(), Box<dyn Error>> {
        let context = checkout.context;
        let id = checkout.id;
        let git = context.git_marker();
        let marker = entry.run_marker(id);
        let old_text = old.to_string();
        for (selected, contents) in [
            (other, old_text.as_str()),
            (next, old_text.as_str()),
            (old, old_text.as_str()),
            (next, "damaged"),
        ] {
            let publish = || context.publish_coordination_run_marker(id, selected);
            for (directory, failure) in [
                (entry.directory(), SyncStep::File),
                (entry.directory(), SyncStep::Directory),
                (context.administrative_directory(), SyncStep::Directory),
            ] {
                fs::write(&git, contents)?;
                fs::write(&marker, other.to_string())?;
                let (result, steps) = sync_tests::record(directory, Some(failure), publish);
                assert!(result.is_err());
                assert_eq!(steps.last(), Some(&failure));
                if directory == entry.directory() {
                    assert_eq!(fs::read_to_string(&git)?, contents);
                    let observed = context.observe_marker(id);
                    if contents == "damaged" {
                        assert!(matches!(observed, MarkerObservation::Malformed(_)));
                    } else {
                        assert!(observed.names(old));
                    }
                } else {
                    assert!(!git.try_exists()?);
                    assert!(context.observe_marker(id).names(selected));
                }
                let expected = if failure == SyncStep::File {
                    other
                } else {
                    selected
                };
                assert_eq!(fs::read_to_string(&marker)?.trim(), expected.to_string());
                publish()?;
                assert!(!git.try_exists()?);
                assert_eq!(fs::read_to_string(&marker)?.trim(), selected.to_string());
            }
        }
        Ok(())
    }

    fn with_migrations(
        check: impl FnOnce(&[ResolvedCheckout<'_>]) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let common = root.path().canonicalize()?;
        let mut registrations = Vec::new();
        for name in ["first", "second"] {
            let directory = common.join(super::LINKED).join(name);
            fs::create_dir_all(&directory)?;
            let path = directory.join("commondir");
            fs::write(&path, "../..")?;
            File::open(&path)?.set_modified(UNIX_EPOCH + REGISTRATION_TIME)?;
            let lane = common.join(name);
            fs::create_dir(&lane)?;
            fs::write(
                lane.join(".git"),
                format!("gitdir: {}", directory.display()),
            )?;
            let context = WorktreeContext::discover(&lane)?;
            let id = WorktreeId::new();
            fs::write(directory.join(WORKTREE_ID_FILE_NAME), id.to_string())?;
            fs::write(context.git_marker(), CoordinationRunId::new().to_string())?;
            registrations.push((context, id, Registration::linked(&path)?));
        }
        let checkouts = registrations
            .iter()
            .map(|(context, id, registration)| ResolvedCheckout {
                context,
                id: *id,
                registration: *registration,
            })
            .collect::<Vec<_>>();
        check(&checkouts)
    }

    fn migrate(checkouts: &[ResolvedCheckout<'_>]) -> Result<super::CheckoutRepairs, String> {
        CheckoutEntry::repair_all(
            checkouts[0].context.common_git_directory(),
            checkouts.iter().copied(),
            |_| false,
            |_, _| true,
        )
        .map_err(|(_, error)| error)
    }

    #[test]
    fn migration_workers_reach_the_limit_and_finish_every_job() -> Result<(), Box<dyn Error>> {
        assert_eq!(CONCURRENT_CHECKOUT_MIGRATIONS, 32);
        with_migrations(|checkouts| {
            let mut jobs = (0..=CONCURRENT_CHECKOUT_MIGRATIONS)
                .map(|_| {
                    let checkout = ResolvedCheckout {
                        id: WorktreeId::new(),
                        ..checkouts[0]
                    };
                    Migration {
                        checkout,
                        entry: checkout.registration.checkout(checkout.context),
                        step: MigrationStep::Publish,
                    }
                })
                .collect::<Vec<_>>();
            // Hold the first jobs until the full group works at the same time.
            let arrivals = Mutex::new(0);
            let ready = Condvar::new();
            let (finished, results) = mpsc::channel();
            let deadline = Instant::now() + Duration::from_secs(10);
            let workers = sync_tests::count_workers(|| {
                Migration::run(jobs.iter_mut().collect(), |job| {
                    let timed_out = {
                        let mut arrived = arrivals.lock().unwrap_or_else(PoisonError::into_inner);
                        *arrived += 1;
                        ready.notify_all();
                        ready
                            .wait_timeout_while(
                                arrived,
                                deadline.saturating_duration_since(Instant::now()),
                                |count| *count < CONCURRENT_CHECKOUT_MIGRATIONS,
                            )
                            .unwrap_or_else(PoisonError::into_inner)
                            .1
                            .timed_out()
                    };
                    if !timed_out {
                        assert!(finished.send(job.checkout.id).is_ok());
                    }
                    Ok(())
                });
            });
            assert_eq!(workers, CONCURRENT_CHECKOUT_MIGRATIONS);
            let completed = results.try_iter().collect::<Vec<_>>();
            assert_eq!(completed.len(), jobs.len());
            for job in jobs {
                assert!(matches!(job.step, MigrationStep::Publish));
                assert!(completed.contains(&job.checkout.id));
            }
            Ok(())
        })
    }

    #[test]
    fn identity_and_marker_syncs_overlap() -> Result<(), Box<dyn Error>> {
        with_migrations(|checkouts| {
            let arrivals = Mutex::new([0, 0]);
            let other = Condvar::new();
            let (record, events) = mpsc::channel();
            let repairs = sync_tests::observe_migration(
                move |path, step| {
                    if step != SyncStep::File {
                        return Ok(());
                    }
                    let group = usize::from(!path.ends_with(super::IDENTITY));
                    let timed_out = {
                        let mut counts = arrivals.lock().unwrap_or_else(PoisonError::into_inner);
                        counts[group] += 1;
                        other.notify_all();
                        other
                            .wait_timeout_while(counts, Duration::from_secs(10), |counts| {
                                counts[group] < 2
                            })
                            .unwrap_or_else(PoisonError::into_inner)
                            .1
                            .timed_out()
                    };
                    if timed_out {
                        return Err(io::Error::other(
                            "the other checkout did not start its sync",
                        ));
                    }
                    record.send(group).map_err(io::Error::other)
                },
                || migrate(checkouts),
            )?;
            assert_repairs(&repairs, None);
            assert_eq!(events.try_iter().collect::<Vec<_>>(), [0, 0, 1, 1]);
            Ok(())
        })
    }

    #[test]
    fn migration_preserves_sync_and_removal_order() -> Result<(), Box<dyn Error>> {
        for repeat_first in [false, true] {
            with_migrations(|checkouts| {
                let mut rows = checkouts.to_vec();
                if repeat_first {
                    rows.insert(0, checkouts[0]);
                }
                let (record, events) = mpsc::channel();
                let repairs = sync_tests::observe_migration(
                    move |path, step| {
                        record
                            .send((path.to_owned(), step))
                            .map_err(io::Error::other)
                    },
                    || migrate(&rows),
                )?;
                assert_repairs(&repairs, None);
                let events = events.try_iter().collect::<Vec<_>>();
                let common = checkouts[0].context.common_git_directory();
                let ledger = checkouts[0].context.ledger_directory();
                let shared = [
                    ledger.join(super::CHECKOUTS),
                    ledger.join(super::LINKED),
                    ledger,
                    common.to_owned(),
                ];
                assert_eq!(events.len(), 7 * checkouts.len() + shared.len());
                for checkout in checkouts {
                    let entry = checkout.registration.checkout(checkout.context);
                    let identity = entry.identity_path();
                    let marker = entry.run_marker(checkout.id);
                    let git = checkout.context.git_marker();
                    let id = checkout
                        .context
                        .administrative_directory()
                        .join(WORKTREE_ID_FILE_NAME);
                    let actual = events
                        .iter()
                        .filter(|(path, _)| {
                            shared.contains(path) || [&identity, &marker, &git, &id].contains(&path)
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    let mut expected = vec![
                        (identity.clone(), SyncStep::File),
                        (identity, SyncStep::Directory),
                    ];
                    expected.extend(
                        shared
                            .iter()
                            .map(|path| (path.clone(), SyncStep::Directory)),
                    );
                    expected.extend([
                        (marker.clone(), SyncStep::File),
                        (marker, SyncStep::Directory),
                        (git.clone(), SyncStep::Removal),
                        (git, SyncStep::Directory),
                        (id, SyncStep::Removal),
                    ]);
                    assert_eq!(actual, expected);
                    assert_eq!(
                        identity::read_worktree_identity(checkout.context)?,
                        checkout.id
                    );
                    assert!(entry.run_marker(checkout.id).is_file());
                    assert!(!checkout.context.git_marker().try_exists()?);
                    assert!(
                        !checkout
                            .context
                            .administrative_directory()
                            .join(WORKTREE_ID_FILE_NAME)
                            .try_exists()?
                    );
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn identity_sync_error_or_panic_affects_only_one_checkout() -> Result<(), Box<dyn Error>> {
        for inject_panic in [false, true] {
            with_migrations(|checkouts| {
                let first = checkouts[0];
                let entry = first.registration.checkout(first.context);
                let identity = entry.identity_path();
                let directory = first.context.administrative_directory();
                let git_id = directory.join(WORKTREE_ID_FILE_NAME);
                let git_marker = first.context.git_marker();
                let run = fs::read_to_string(&git_marker)?;
                let failure = if inject_panic {
                    entry.0
                } else {
                    identity.with_extension("tmp")
                };
                let repairs = sync_tests::observe_migration(
                    move |path, step| {
                        if path == identity && step == SyncStep::File {
                            assert!(!inject_panic, "injected identity sync panic");
                            return Err(io::Error::other("injected identity sync error"));
                        }
                        Ok(())
                    },
                    || migrate(checkouts),
                )?;
                assert_repairs(&repairs, Some(&failure));
                assert_eq!(fs::read_to_string(&git_id)?, first.id.to_string());
                assert_eq!(fs::read_to_string(&git_marker)?, run);
                for checkout in checkouts {
                    let directory = checkout.context.administrative_directory();
                    let failed = checkout.id == first.id;
                    assert_eq!(directory.join(WORKTREE_ID_FILE_NAME).try_exists()?, failed);
                    assert_eq!(checkout.context.git_marker().try_exists()?, failed);
                    let entry = checkout.registration.checkout(checkout.context);
                    assert_eq!(entry.run_marker(checkout.id).try_exists()?, !failed);
                }
                assert_repairs(&migrate(checkouts)?, None);
                assert!(!git_id.try_exists()?);
                assert!(!git_marker.try_exists()?);
                assert_eq!(identity::read_worktree_identity(first.context)?, first.id);
                let marker = first.context.test_entry_marker(first.id)?;
                assert_eq!(fs::read_to_string(marker)?.trim(), run);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn marker_error_or_panic_affects_only_one_checkout() -> Result<(), Box<dyn Error>> {
        with_migrations(|checkouts| {
            let mut first = checkouts[0];
            let mut other = checkouts[1];
            let mut run = fs::read_to_string(first.context.git_marker())?;
            let mut other_run = fs::read_to_string(other.context.git_marker())?;
            // Each pass retries the previous failure while the other checkout fails.
            for (step, in_git, inject_panic) in [
                (SyncStep::File, false, false),
                (SyncStep::Directory, false, false),
                (SyncStep::Removal, true, false),
                (SyncStep::Directory, true, false),
                (SyncStep::Directory, true, true),
            ] {
                let entry = first.registration.checkout(first.context);
                let marker = entry.run_marker(first.id);
                let git = first.context.git_marker();
                let directory = first.context.administrative_directory();
                let git_id = directory.join(WORKTREE_ID_FILE_NAME);
                if !git_id.try_exists()? {
                    fs::write(&git_id, first.id.to_string())?;
                    first.context.move_marker_to_git(first.id)?;
                }
                let target = if in_git { git.clone() } else { marker.clone() };
                let repairs = sync_tests::observe_migration(
                    move |path, observed| {
                        if path == target && observed == step {
                            assert!(!inject_panic, "injected marker panic");
                            return Err(io::Error::other("injected marker error"));
                        }
                        Ok(())
                    },
                    || migrate(checkouts),
                )?;
                assert_eq!(repairs.failures.len(), 1);
                let (failure, message) = &repairs.failures[0];
                if inject_panic {
                    assert!(message.contains("panicked"));
                } else {
                    assert!(message.contains("injected marker error"));
                }
                if inject_panic || (!in_git && step == SyncStep::Directory) {
                    assert_eq!(failure, &entry.0);
                } else if step == SyncStep::File {
                    assert_eq!(failure.parent(), Some(entry.0.as_path()));
                } else if step == SyncStep::Removal {
                    assert_eq!(failure, &git);
                } else {
                    assert_eq!(failure, directory);
                }
                assert_eq!(fs::read_to_string(&git_id)?, first.id.to_string());
                if in_git && step == SyncStep::Directory {
                    assert!(!git.try_exists()?);
                } else {
                    assert_eq!(fs::read_to_string(&git)?.trim(), run);
                }
                if step == SyncStep::File {
                    assert!(!marker.try_exists()?);
                } else {
                    assert_eq!(fs::read_to_string(&marker)?.trim(), run);
                }
                assert_migrated(other, &other_run)?;
                mem::swap(&mut first, &mut other);
                mem::swap(&mut run, &mut other_run);
            }
            assert_repairs(&migrate(checkouts)?, None);
            assert_migrated(other, &other_run)
        })
    }

    fn assert_migrated(checkout: ResolvedCheckout<'_>, run: &str) -> Result<(), Box<dyn Error>> {
        let context = checkout.context;
        let git_id = context
            .administrative_directory()
            .join(WORKTREE_ID_FILE_NAME);
        assert!(!git_id.try_exists()?);
        assert!(!context.git_marker().try_exists()?);
        assert_eq!(identity::read_worktree_identity(context)?, checkout.id);
        let marker = context.test_entry_marker(checkout.id)?;
        assert_eq!(fs::read_to_string(marker)?.trim(), run);
        Ok(())
    }

    #[test]
    fn migration_failures_follow_checkout_order() -> Result<(), Box<dyn Error>> {
        check_failure_order(SyncStep::File)?;
        check_failure_order(SyncStep::Removal)
    }

    fn check_failure_order(failure: SyncStep) -> Result<(), Box<dyn Error>> {
        with_migrations(|checkouts| {
            let (targets, expected): (Vec<_>, Vec<_>) = checkouts
                .iter()
                .map(|checkout| {
                    if failure == SyncStep::Removal {
                        let git = checkout.context.git_marker();
                        return (git.clone(), git);
                    }
                    let entry = checkout.registration.checkout(checkout.context);
                    let identity = entry.identity_path();
                    let temporary = identity.with_extension("tmp");
                    (identity, temporary)
                })
                .unzip();
            let (started, first) = mpsc::channel();
            let (finished, second) = mpsc::channel();
            let first = Mutex::new(first);
            let second = Mutex::new(second);
            let repairs = sync_tests::observe_migration(
                move |path, step| {
                    if step == failure && path == targets[0] {
                        started.send(()).map_err(io::Error::other)?;
                        if second
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .recv_timeout(Duration::from_secs(10))
                            .is_err()
                        {
                            return Ok(());
                        }
                    } else if step == failure && path == targets[1] {
                        // Both workers must hold a job before the second worker can finish.
                        if first
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .recv_timeout(Duration::from_secs(10))
                            .is_err()
                        {
                            return Ok(());
                        }
                        sync_tests::notify_after_worker(finished.clone());
                    } else {
                        return Ok(());
                    }
                    Err(io::Error::other("injected migration error"))
                },
                || migrate(checkouts),
            )?;
            let paths = repairs
                .failures
                .into_iter()
                .map(|(path, _)| path)
                .collect::<Vec<_>>();
            assert_eq!(paths, expected);
            Ok(())
        })
    }

    #[test]
    fn shared_sync_failure_keeps_every_git_identity_until_retry() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let common = root.path().canonicalize()?;
        let mut registrations = Vec::new();
        let run = CoordinationRunId::new();
        for name in ["first", "second"] {
            let directory = common.join("worktrees").join(name);
            fs::create_dir_all(&directory)?;
            let path = directory.join("commondir");
            fs::write(&path, "../..")?;
            File::open(&path)?.set_modified(UNIX_EPOCH + REGISTRATION_TIME)?;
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
            fs::write(context.git_marker(), run.to_string())?;
            registrations.push((context, id, mark));
        }
        let repair = || {
            CheckoutEntry::repair_all(
                &common,
                registrations
                    .iter()
                    .map(|(context, id, mark)| ResolvedCheckout {
                        context,
                        id: *id,
                        registration: *mark,
                    }),
                |_| false,
                |_, candidate| candidate == run,
            )
            .map_err(|(_, error)| error)
        };
        let parent = common.parent().ok_or("missing parent")?;
        let (result, steps) = sync_tests::record(parent, Some(SyncStep::Directory), repair);
        assert_repairs(&result?, Some(&common));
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
            assert_eq!(fs::read_to_string(context.git_marker())?, run.to_string());
            assert!(mark.link_matches(context));
            let saved = entry.read()?;
            assert_eq!(saved.id, *id);
            assert_eq!(saved.mark, mark.mark());
        }
        let (result, steps) =
            sync_tests::record(&common.join(super::LEDGER_DIRECTORY_NAME), None, repair);
        assert_repairs(&result?, None);
        assert_eq!(steps, [SyncStep::Directory, SyncStep::Directory]);
        for (context, id, _) in &registrations {
            assert!(
                !context
                    .administrative_directory()
                    .join(WORKTREE_ID_FILE_NAME)
                    .try_exists()?
            );
            assert_eq!(identity::read_worktree_identity(context)?, *id);
            assert!(!context.git_marker().try_exists()?);
            assert_eq!(
                fs::read_to_string(context.test_entry_marker(*id)?)?.trim(),
                run.to_string()
            );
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
        let original = File::open(entry.identity_path())?;
        let repair = || {
            CheckoutEntry::repair_all(
                context.common_git_directory(),
                std::iter::once(ResolvedCheckout {
                    context: &context,
                    id,
                    registration: Registration::Main,
                }),
                |_| false,
                |_, _| false,
            )
            .map_err(|(_, error)| error)
        };
        let identity = entry.identity_path();
        let (result, steps) = sync_tests::record(&entry.0, Some(SyncStep::File), repair);
        assert_repairs(&result?, Some(&identity));
        assert_eq!(steps, [SyncStep::File]);
        assert_eq!(fs::read_to_string(&git)?.trim(), id.to_string());
        let (result, steps) = sync_tests::record(&entry.0, Some(SyncStep::Directory), repair);
        assert_repairs(&result?, Some(&entry.0));
        assert_eq!(steps, [SyncStep::File, SyncStep::Directory]);
        assert_eq!(fs::read_to_string(&git)?.trim(), id.to_string());
        let saved = entry.read()?;
        assert_eq!(saved.id, id);
        assert_eq!(saved.mark, Registration::Main.mark());
        let (result, steps) = sync_tests::record(&entry.0, None, repair);
        assert_repairs(&result?, None);
        assert_eq!(steps, [SyncStep::File, SyncStep::Directory]);
        assert!(!git.try_exists()?);

        let (result, steps) = sync_tests::record(&entry.0, None, repair);
        assert_repairs(&result?, None);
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
        assert_repairs(&repair()?, None);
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
        let (result, steps) = sync_tests::record(&entry.0, None, repair);
        assert_repairs(&result?, None);
        assert_eq!(steps, Vec::<SyncStep>::new());
        assert_eq!(fs::read_to_string(&legacy)?, "newer");
        fs::remove_dir(entry.baseline(id))?;
        assert_repairs(&repair()?, None);
        assert!(!legacy.try_exists()?);
        assert_eq!(fs::read_to_string(entry.baseline(id))?, "newer");

        assert_eq!(identity::read_worktree_identity(&context)?, id);
        assert!(!git.try_exists()?);
        Ok(())
    }
}
