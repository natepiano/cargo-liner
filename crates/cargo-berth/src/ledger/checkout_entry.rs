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

/// The ledger directory for a checkout.
pub(crate) struct CheckoutEntry(PathBuf);

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CheckoutIdentity {
    id:   WorktreeId,
    mark: BirthMark,
}

impl BirthMark {
    const fn time(self) -> (i64, u32) {
        match self {
            Self::Linked {
                seconds,
                nanoseconds,
            } => (seconds, nanoseconds.get()),
            Self::LinkedWholeSecond { seconds, .. } => (seconds, 0),
            Self::Main => (0, 0),
        }
    }
}

#[derive(Clone, Copy)]
enum IndexScope {
    CompletePass,
    Creation(Registration),
}

#[derive(Default)]
struct EntryIndex {
    registrations: HashMap<PathBuf, Registration>,
    legacy:        Vec<CheckoutEntry>,
    unregistered:  HashSet<WorktreeId>,
}

fn children(directory: &Path) -> io::Result<impl Iterator<Item = io::Result<fs::DirEntry>>> {
    let items = match fs::read_dir(directory) {
        Ok(items) => Some(items),
        Err(error) if error.kind() == ErrorKind::NotFound && missing(directory) => None,
        Err(error) => return Err(error),
    };
    Ok(items.into_iter().flatten())
}

impl EntryIndex {
    fn recover(
        common: &Path,
        scope: IndexScope,
        held: impl Fn(WorktreeId) -> bool,
    ) -> io::Result<Self> {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let mut index = Self::default();
        let mut current = HashSet::new();
        let mut counts = HashMap::new();
        if matches!(scope, IndexScope::CompletePass) {
            index.register(common, &ledger, &mut current, &mut counts)?;
        }
        let mut old = Vec::new();
        for item in children(&ledger.join(CHECKOUTS))? {
            let item = item?;
            if item.file_type()?.is_dir() && !current.contains(&item.path()) {
                let entry = CheckoutEntry(item.path());
                let saved = entry.read();
                old.push((entry, saved));
            }
        }
        if let IndexScope::Creation(registration) = scope {
            let time = registration.mark().time();
            let matches = |(_, saved): &(CheckoutEntry, io::Result<CheckoutIdentity>)| {
                saved.as_ref().is_ok_and(|s| s.mark.time() == time)
            };
            if !old.iter().any(matches) {
                return Ok(index);
            }
            index.register(common, &ledger, &mut current, &mut counts)?;
            old.retain(|(e, _)| !current.contains(&e.0));
            if !old.iter().any(matches) {
                return Ok(index);
            }
        }
        let mut links = index.links(&ledger)?;
        // A damaged identity has no reliable time. It could match any group.
        let mut uncertain = false;
        let mut candidates = HashMap::new();
        for (entry, saved) in &old {
            if let Ok(saved) = saved {
                if saved.mark == BirthMark::Main {
                    continue;
                }
                // A move needs one registration and one candidate in this group.
                let time = saved.mark.time();
                *counts.entry(time).or_default() += 1;
                candidates.insert(time, (entry, saved));
            } else {
                uncertain |= fs::remove_dir(&entry.0).is_err();
            }
        }
        let mut moves = Vec::new();
        for (directory, registration) in &index.registrations {
            let entry = CheckoutEntry(registration.entry(&ledger));
            let link = link_path(&ledger, directory)?;
            let target = registration.entry(Path::new(".."));
            if links.get(&link) == Some(&target) {
                links.remove(&link);
                continue;
            }
            let time = registration.mark().time();
            if !uncertain
                && counts.get(&time) == Some(&2)
                && let Some(&(source, saved)) = candidates.get(&time)
                && links.get(&link) == Some(&source.relative_target()?)
                && entry.check_directory().is_ok()
                && missing(&entry.identity_path())
                && missing(&directory.join(WORKTREE_ID_FILE_NAME))
            {
                moves.push((directory, registration, entry, source, saved, link));
            }
        }
        for (directory, registration, entry, source, saved, link) in moves {
            entry.restore(directory, *registration, source, saved)?;
            entry.install_link(&ledger, directory)?;
            links.remove(&link);
        }
        for path in links.keys() {
            fs::remove_file(path)?;
        }
        if matches!(scope, IndexScope::CompletePass) {
            for (entry, saved) in old {
                let Ok(saved) = saved else {
                    continue;
                };
                if !held(saved.id) {
                    drop(fs::remove_dir_all(entry.0));
                } else if !missing(&entry.0) {
                    index.unregistered.insert(saved.id);
                }
            }
        }
        Ok(index)
    }

    fn links(&mut self, ledger: &Path) -> io::Result<HashMap<PathBuf, PathBuf>> {
        let mut links = HashMap::new();
        for item in children(&ledger.join(LINKED))? {
            let item = item?;
            let kind = item.file_type()?;
            if kind.is_dir() {
                self.legacy.push(CheckoutEntry(item.path()));
            } else if kind.is_symlink() {
                links.insert(item.path(), fs::read_link(item.path())?);
            }
        }
        Ok(links)
    }

    fn register(
        &mut self,
        common: &Path,
        ledger: &Path,
        current: &mut HashSet<PathBuf>,
        counts: &mut HashMap<(i64, u32), usize>,
    ) -> io::Result<()> {
        for item in children(&common.join(LINKED))? {
            let item = item?;
            if item.file_type()?.is_file() {
                continue;
            }
            let directory = item.path();
            let path = directory.join("commondir");
            let registration = match Registration::linked(&path) {
                Err(error)
                    if error.kind() == ErrorKind::NotFound
                        && missing(&path)
                        && directory.is_dir() =>
                {
                    continue;
                },
                other => other?,
            };
            current.insert(registration.entry(ledger));
            *counts.entry(registration.mark().time()).or_default() += 1;
            self.registrations.insert(directory, registration);
        }
        Ok(())
    }
}

impl ResolvedCheckout<'_> {
    fn needs_migration(self) -> bool {
        let directory = self.context.administrative_directory();
        let entry = self.registration.checkout(self.context);
        if entry.check_directory().is_err() {
            return false;
        }
        if directory.join(WORKTREE_ID_FILE_NAME).is_file() {
            return matches!(RecordedIdentity::git(directory), Ok(RecordedIdentity::Present(id)) if id == self.id)
                && self
                    .registration
                    .verify(directory, self.context.worktree_kind())
                    .is_ok();
        }
        if directory.join(LEGACY_BASELINE).is_file()
            && matches!(
                RecordedIdentity::git(directory),
                Ok(RecordedIdentity::Absent)
            )
            && entry.read().is_ok_and(|saved| saved == self.expected())
        {
            drop(entry.baseline_path(directory, self.id));
        }
        false
    }

    fn remove_git_identity(self) {
        let directory = self.context.administrative_directory();
        let entry = self.registration.checkout(self.context);
        if entry.verify_link(self.context).is_ok()
            && entry.check_directory().is_ok()
            && entry.read().is_ok_and(|saved| saved == self.expected())
            && let Ok(folder) = self.registration.open_checked(directory)
            && file_at(&folder, WORKTREE_ID_FILE_NAME)
                .and_then(io::read_to_string)
                .is_ok_and(|text| text.trim().parse::<WorktreeId>().ok() == Some(self.id))
            && unlinkat(&folder, WORKTREE_ID_FILE_NAME, AtFlags::empty()).is_ok()
        {
            entry.remove_obsolete(self.id);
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
    let flags = OFlags::RDONLY | OFlags::CLOEXEC;
    Ok(openat(folder, name, flags, Mode::empty())?.into())
}

impl Registration {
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

    pub(crate) fn verify(self, directory: &Path, kind: WorktreeKind) -> Result<(), LedgerError> {
        if Self::read(directory, kind).ok() == Some(self) {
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
        if registration != Registration::Main {
            let index = EntryIndex::recover(common, IndexScope::Creation(registration), |_| true)
                .map_err(LedgerError::io_at("restore the checkout entry", directory))?;
            if !index.registrations.is_empty()
                && let RecordedIdentity::Present(id) = entry.observe(registration.mark())?
            {
                registration.verify(directory, context.worktree_kind())?;
                return Ok(id);
            }
        }
        registration.verify(directory, context.worktree_kind())?;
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
            drop(entry.install_link(&context.ledger_directory(), directory));
        }
        entry.remove_obsolete(expected.id);
        Ok(expected.id)
    }

    fn verify(
        &self,
        context: &WorktreeContext,
        registration: Registration,
        expected: &CheckoutIdentity,
    ) -> Result<(), LedgerError> {
        let kind = context.worktree_kind();
        let path = self.identity_path();
        let failure = |error| LedgerError::io("verify the checkout identity", &path, error);
        registration.verify(context.administrative_directory(), kind)?;
        self.check_directory().map_err(failure)?;
        if self.read().map_err(failure)? != *expected {
            return Err(failure(io::Error::other("checkout identity changed")));
        }
        Ok(())
    }

    /// The lock covers the copy decision, migration and final Git cleanup.
    pub(crate) fn repair_all<'a>(
        common: &Path,
        checkouts: impl Iterator<Item = ResolvedCheckout<'a>>,
        held: impl Fn(WorktreeId) -> bool,
    ) -> io::Result<HashSet<WorktreeId>> {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let mut index = EntryIndex::recover(common, IndexScope::CompletePass, &held)?;
        let mut owners = HashMap::new();
        if !index.legacy.is_empty() {
            for (directory, registration) in &index.registrations {
                if let Ok(RecordedIdentity::Present(id)) = RecordedIdentity::git(directory)
                    && registration.verify(directory, WorktreeKind::Linked).is_ok()
                {
                    owners.insert(checkout_names::baseline(id), *registration);
                    owners.insert(checkout_names::marker(id), *registration);
                }
            }
        }
        let mut pending: Vec<_> = checkouts
            .filter(|checkout| {
                let directory = checkout.context.administrative_directory();
                (checkout.registration == Registration::Main
                    || index.registrations.get(directory) == Some(&checkout.registration))
                    && checkout.needs_migration()
            })
            .collect();
        for source in &index.legacy {
            for file in fs::read_dir(&source.0)? {
                let file = file?;
                let name = file.file_name();
                if let Some(owner) = owners.get(name.to_string_lossy().as_ref())
                    && file.file_type()?.is_file()
                {
                    let entry = Self(owner.entry(&ledger));
                    entry.prepare()?;
                    let target = entry.0.join(&name);
                    if missing(&target) {
                        fs::rename(file.path(), target)?;
                    }
                }
            }
        }
        pending.retain(|checkout| {
            let entry = checkout.registration.checkout(checkout.context);
            entry
                .migrate(checkout.context, &checkout.expected(), &held)
                .is_ok()
        });
        for source in index.legacy {
            if let Ok(saved) = source.read()
                && held(saved.id)
                && !owners.contains_key(&checkout_names::marker(saved.id))
            {
                let parent = ledger.join(CHECKOUTS);
                fs::create_dir_all(&parent)?;
                let archive = Self(parent.join(saved.id.to_string()));
                archive.check_directory()?;
                archive.take_files(&source)?;
                index.unregistered.insert(saved.id);
            } else {
                fs::remove_dir_all(source.0)?;
            }
        }
        for (directory, registration) in index.registrations {
            let entry = Self(registration.entry(&ledger));
            if entry.check_directory().is_ok()
                && entry.identity_path().is_file()
                && missing(&link_path(&ledger, &directory)?)
            {
                drop(entry.install_link(&ledger, &directory));
            }
        }
        let linked = pending.iter().any(|c| c.registration != Registration::Main);
        if !pending.is_empty() && Self::sync_shared(common, linked).is_ok() {
            for checkout in pending {
                checkout.remove_git_identity();
            }
        }
        Ok(index.unregistered)
    }

    fn archive(&self, ledger: &Path, id: WorktreeId) -> io::Result<()> {
        let archive = Self(ledger.join(CHECKOUTS).join(id.to_string()));
        archive.prepare()?;
        for name in [
            checkout_names::baseline(id),
            checkout_names::marker(id),
            IDENTITY.to_owned(),
        ] {
            let old = self.0.join(&name);
            if !missing(&old) {
                fs::rename(old, archive.0.join(name))?;
            }
        }
        Ok(())
    }

    fn sync_shared(common: &Path, linked: bool) -> io::Result<()> {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        if linked {
            publication::sync_parent(&ledger.join(CHECKOUTS))?;
            publication::sync_parent(&ledger.join(LINKED))?;
        }
        publication::sync_parent(&ledger)?;
        publication::sync_parent(common)
    }

    fn migrate(
        &self,
        context: &WorktreeContext,
        expected: &CheckoutIdentity,
        held: &impl Fn(WorktreeId) -> bool,
    ) -> Result<(), LedgerError> {
        if let RecordedIdentity::Present(id) = self.observe(expected.mark)? {
            if id == expected.id {
                return publication::sync_existing(&self.0, &self.identity_path())
                    .map_err(LedgerError::Io);
            }
            if held(id) {
                self.archive(&context.ledger_directory(), id)
                    .map_err(LedgerError::io_at("keep the previous checkout", &self.0))?;
            }
        }
        self.publish(expected)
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

    fn remove_obsolete(&self, id: WorktreeId) {
        if self.check_directory().is_err() {
            return;
        }
        let baseline = self.baseline(id);
        let marker = self.run_marker(id);
        for path in self
            .files_matching(|name| {
                Self::is_baseline(name)
                    || name
                        .strip_prefix(COORDINATION_RUN_MARKER_ENTRY_PREFIX)
                        .is_some_and(|id| id.parse::<WorktreeId>().is_ok())
            })
            .filter(|path| path != &baseline && path != &marker)
        {
            drop(fs::remove_file(path));
        }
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
        name.strip_prefix("bash-")
            .and_then(|id| id.strip_suffix(".json"))
            .is_some()
    }

    fn files_matching(&self, matches: impl Fn(&str) -> bool) -> impl Iterator<Item = PathBuf> {
        fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(move |file| matches(&file.file_name().to_string_lossy()))
            .map(|file| file.path())
    }

    fn verify_link(&self, context: &WorktreeContext) -> io::Result<()> {
        if context.worktree_kind() == WorktreeKind::Main
            || fs::read_link(link_path(
                &context.ledger_directory(),
                context.administrative_directory(),
            )?)? == self.relative_target()?
        {
            return Ok(());
        }
        Err(io::Error::other("the checkout link changed"))
    }

    fn relative_target(&self) -> io::Result<PathBuf> {
        let name = self
            .0
            .file_name()
            .ok_or_else(|| io::Error::other("missing checkout name"))?;
        Ok(Path::new("..").join(CHECKOUTS).join(name))
    }

    fn install_link(&self, ledger: &Path, directory: &Path) -> io::Result<()> {
        let link = link_path(ledger, directory)?;
        let target = self.relative_target()?;
        let current = Registration::linked(&directory.join("commondir"))?;
        if current.entry(ledger) != self.0 {
            return Err(io::Error::other("the registration changed"));
        }
        let parent = ledger.join(LINKED);
        fs::create_dir_all(&parent)?;
        let temporary = parent.join(format!(".{}.tmp", Uuid::now_v7()));
        symlink(target, &temporary)?;
        if let Err(error) = fs::rename(&temporary, link) {
            drop(fs::remove_file(temporary));
            return Err(error);
        }
        Ok(())
    }

    fn restore(
        &self,
        directory: &Path,
        registration: Registration,
        source: &Self,
        saved: &CheckoutIdentity,
    ) -> io::Result<()> {
        self.check_directory()?;
        if Registration::linked(&directory.join("commondir"))? != registration
            || !missing(&self.identity_path())
            || !missing(&directory.join(WORKTREE_ID_FILE_NAME))
        {
            return Err(io::Error::other(
                "the registration changed. Run the command again.",
            ));
        }
        if saved.mark != registration.mark() {
            source
                .publish(&CheckoutIdentity {
                    id:   saved.id,
                    mark: registration.mark(),
                })
                .map_err(io::Error::other)?;
        }
        self.take_files(source)
    }

    fn take_files(&self, source: &Self) -> io::Result<()> {
        if missing(&self.0) {
            return fs::rename(&source.0, &self.0);
        }
        for item in fs::read_dir(&source.0)? {
            let item = item?;
            if item.file_name() != IDENTITY {
                let target = self.0.join(item.file_name());
                if missing(&target) {
                    fs::rename(item.path(), target)?;
                }
            }
        }
        fs::rename(source.identity_path(), self.identity_path())?;
        fs::remove_dir_all(&source.0)
    }
}

fn link_path(ledger: &Path, directory: &Path) -> io::Result<PathBuf> {
    Ok(ledger.join(LINKED).join(
        directory
            .file_name()
            .ok_or_else(|| io::Error::other("missing registration name"))?,
    ))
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
        let repair = || {
            assert!(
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
                )
                .is_ok_and(|unregistered| unregistered.is_empty())
            );
        };
        let parent = common.parent().ok_or("missing parent")?;
        let ((), steps) = sync_tests::record(parent, Some(SyncStep::Directory), repair);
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
            entry.verify_link(context)?;
            assert_eq!(entry.read()?.id, *id);
        }
        let ((), steps) =
            sync_tests::record(&common.join(super::LEDGER_DIRECTORY_NAME), None, repair);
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
        let repair = || {
            assert!(
                CheckoutEntry::repair_all(
                    context.common_git_directory(),
                    std::iter::once(super::ResolvedCheckout {
                        context: &context,
                        id,
                        registration: Registration::Main,
                    }),
                    |_| false,
                )
                .is_ok_and(|unregistered| unregistered.is_empty())
            );
        };
        let ((), steps) = sync_tests::record(&entry.0, Some(SyncStep::File), repair);
        assert_eq!(steps, [SyncStep::File]);
        assert_eq!(fs::read_to_string(&git)?.trim(), id.to_string());
        let ((), steps) = sync_tests::record(&entry.0, Some(SyncStep::Directory), repair);
        assert_eq!(steps, [SyncStep::File, SyncStep::Directory]);
        assert_eq!(fs::read_to_string(&git)?.trim(), id.to_string());
        assert_eq!(entry.read()?.id, id);
        let ((), steps) = sync_tests::record(&entry.0, None, repair);
        assert_eq!(steps, [SyncStep::File, SyncStep::Directory]);
        assert!(!git.try_exists()?);

        let ((), steps) = sync_tests::record(&entry.0, None, repair);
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
        repair();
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
        let ((), steps) = sync_tests::record(&entry.0, None, repair);
        assert_eq!(steps, Vec::<SyncStep>::new());
        assert_eq!(fs::read_to_string(&legacy)?, "newer");
        fs::remove_dir(entry.baseline(id))?;
        repair();
        assert!(!legacy.try_exists()?);
        assert_eq!(fs::read_to_string(entry.baseline(id))?, "newer");

        assert_eq!(identity::read_worktree_identity(&context)?, id);
        assert!(!git.try_exists()?);
        Ok(())
    }
}
