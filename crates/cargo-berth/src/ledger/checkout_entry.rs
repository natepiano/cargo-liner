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
use crate::coordination_identity;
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

/// The old reader uses this relative link. A real directory belongs to install 27.
enum CompatibilityLink {
    Current,
    Other(PathBuf),
    Absent,
    Occupied,
}

impl CompatibilityLink {
    fn observe(path: &Path, target: &Path) -> io::Result<Self> {
        match fs::read_link(path) {
            Ok(current) if current == target => Ok(Self::Current),
            Ok(other) => Ok(Self::Other(other)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::Absent),
            Err(error) if error.kind() == ErrorKind::InvalidInput => Ok(Self::Occupied),
            Err(error) => Err(error),
        }
    }
}

enum IndexScope {
    CompletePass,
    Creation(Registration),
}

/// One locked observation includes prunable registrations and unowned entries.
#[derive(Default)]
struct EntryIndex {
    registrations: HashMap<PathBuf, Registration>,
    counts:        HashMap<(i64, u32), usize>,
    candidates:    HashMap<(i64, u32), Vec<CheckoutEntry>>,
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
    fn read(common: &Path, scope: IndexScope) -> io::Result<Self> {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let mut entries = Vec::new();
        for item in children(&ledger.join(CHECKOUTS))? {
            let path = item?.path();
            if let Some(old) = Registration::from_entry(&ledger, &path) {
                if let IndexScope::Creation(registration) = &scope
                    && registration.time() != old.time()
                {
                    continue;
                }
                entries.push((old, CheckoutEntry(path)));
            }
        }
        if entries.is_empty() && matches!(scope, IndexScope::Creation(_)) {
            return Ok(Self::default());
        }
        let mut registrations = HashMap::new();
        let mut current = HashSet::new();
        let mut counts = HashMap::new();
        for item in children(&common.join(LINKED))? {
            let item = item?;
            if item.file_type()?.is_file() {
                continue;
            }
            let directory = item.path();
            let path = directory.join("commondir");
            let registration = match Registration::linked(&path) {
                Ok(registration) => registration,
                Err(error)
                    if error.kind() == ErrorKind::NotFound
                        && missing(&path)
                        && directory.is_dir() =>
                {
                    continue;
                },
                Err(error) => return Err(error),
            };
            registrations.insert(directory, registration);
            current.insert(registration);
            *counts.entry(registration.time()).or_default() += 1;
        }
        let mut candidates = HashMap::<_, Vec<_>>::new();
        for (old, entry) in entries {
            if !current.contains(&old) {
                candidates.entry(old.time()).or_default().push(entry);
            }
        }
        for entries in candidates.values_mut() {
            entries.sort_by(|a, b| a.0.cmp(&b.0));
        }
        Ok(Self {
            registrations,
            counts,
            candidates,
        })
    }
}

impl Registration {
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

    fn read(&self, kind: WorktreeKind) -> io::Result<CheckoutIdentity> {
        let file = File::open(self.identity_path())?;
        let identity: CheckoutIdentity = serde_json::from_reader(BufReader::new(file))?;
        match (kind, identity.mark) {
            (WorktreeKind::Main, BirthMark::Main)
            | (
                WorktreeKind::Linked,
                BirthMark::LinkedWholeSecond { .. } | BirthMark::Linked { .. },
            ) => Ok(identity),
            _ => Err(io::Error::other("invalid checkout birth mark")),
        }
    }

    pub(super) fn observe(
        &self,
        kind: WorktreeKind,
        mark: BirthMark,
    ) -> Result<RecordedIdentity, LedgerError> {
        let failure =
            |error| LedgerError::io("read the checkout entry", &self.identity_path(), error);
        match self.read(kind) {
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
        if registration != Registration::Main
            && !missing(&context.ledger_directory().join(CHECKOUTS))
        {
            let restore = || -> io::Result<_> {
                let index = EntryIndex::read(common, IndexScope::Creation(registration))?;
                if index.candidates.is_empty() {
                    return Ok(RecordedIdentity::Absent);
                }
                let (link, target) = entry.link_paths(&context.ledger_directory(), directory)?;
                let state = CompatibilityLink::observe(&link, &target)?;
                index.restore(directory, registration, &entry, &state)
            };
            if let RecordedIdentity::Present(id) =
                restore().map_err(LedgerError::io_at("restore the checkout entry", directory))?
            {
                registration.verify(directory, context.worktree_kind())?;
                drop(entry.link(context));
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
                && (published
                    || entry
                        .read(context.worktree_kind())
                        .is_ok_and(|saved| saved == expected))
            {
                drop(fs::remove_file(entry.identity_path()));
            }
            return Err(error);
        }
        drop(entry.link(context));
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
        if self.read(kind).map_err(failure)? != *expected {
            return Err(failure(io::Error::other("checkout identity changed")));
        }
        Ok(())
    }

    /// The caller holds the ledger lock. Finish all links before the first entry sync.
    pub(crate) fn repair_all<'a>(
        common: &Path,
        checkouts: impl Iterator<Item = ResolvedCheckout<'a>>,
        held: impl Fn(WorktreeId) -> bool,
    ) -> HashSet<PathBuf> {
        let index = EntryIndex::read(common, IndexScope::CompletePass);
        let blocked = index.as_ref().map_or_else(
            |_| HashSet::new(),
            |index| index.repair_links(common, &held),
        );
        let mut pending = Vec::new();
        for checkout in checkouts {
            let ResolvedCheckout {
                context,
                id,
                registration,
            } = checkout;
            let directory = context.administrative_directory();
            if registration != Registration::Main
                && (blocked.contains(directory)
                    || !index.as_ref().is_ok_and(|index| {
                        index.registrations.get(directory) == Some(&registration)
                    }))
            {
                continue;
            }
            let entry = registration.checkout(context);
            if entry.check_directory().is_err() {
                continue;
            }
            let expected = CheckoutIdentity {
                id,
                mark: registration.mark(),
            };
            if directory.join(WORKTREE_ID_FILE_NAME).is_file() {
                pending.push((entry, checkout, expected));
            } else if directory.join(LEGACY_BASELINE).is_file()
                && matches!(
                    RecordedIdentity::git(directory),
                    Ok(RecordedIdentity::Absent)
                )
                && entry
                    .read(context.worktree_kind())
                    .is_ok_and(|saved| saved == expected)
            {
                drop(entry.baseline_path(directory, id));
            }
        }
        pending.retain(|(entry, checkout, expected)| {
            let context = checkout.context;
            checkout
                .registration
                .verify(context.administrative_directory(), context.worktree_kind())
                .is_ok()
                && Self::source_matches(context, expected)
                && entry.migrate(context, expected).is_ok()
        });
        let linked = pending
            .iter()
            .any(|(_, checkout, _)| checkout.registration != Registration::Main);
        if !pending.is_empty() && Self::sync_shared(common, linked).is_ok() {
            for (entry, checkout, expected) in pending {
                let context = checkout.context;
                let directory = context.administrative_directory();
                if entry.verify_link(context).is_ok()
                    && entry
                        .verify(context, checkout.registration, &expected)
                        .is_ok()
                    && Self::source_matches(context, &expected)
                    && fs::remove_file(directory.join(WORKTREE_ID_FILE_NAME)).is_ok()
                {
                    entry.remove_obsolete(expected.id);
                    drop(entry.baseline_path(directory, expected.id));
                }
            }
        }
        blocked
    }

    fn source_matches(context: &WorktreeContext, expected: &CheckoutIdentity) -> bool {
        matches!(RecordedIdentity::git(context.administrative_directory()), Ok(RecordedIdentity::Present(id)) if id == expected.id)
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
    ) -> Result<(), LedgerError> {
        if let RecordedIdentity::Present(id) =
            self.observe(context.worktree_kind(), expected.mark)?
        {
            if id != expected.id {
                return Err(LedgerError::io(
                    "verify the checkout entry",
                    &self.identity_path(),
                    io::Error::other("the Git and entry identities differ"),
                ));
            }
            publication::sync_existing(&self.0, &self.identity_path()).map_err(LedgerError::Io)?;
            return Ok(());
        }
        self.publish(expected)
    }

    fn publish(&self, identity: &CheckoutIdentity) -> Result<(), LedgerError> {
        self.prepare()
            .map_err(LedgerError::io_at("create the checkout entry", &self.0))?;
        let path = self.identity_path();
        let temporary = path.with_extension("tmp");
        // Only the lock holder writes this file. Remove a partial write before exclusive creation.
        if let Err(error) = fs::remove_file(&temporary)
            && error.kind() != ErrorKind::NotFound
        {
            return Err(LedgerError::io(
                "remove the unfinished identity",
                &temporary,
                error,
            ));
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

    fn link(&self, context: &WorktreeContext) -> io::Result<()> {
        if context.worktree_kind() == WorktreeKind::Main {
            return Ok(());
        }
        let ledger = context.ledger_directory();
        let directory = context.administrative_directory();
        let (link, target) = self.link_paths(&ledger, directory)?;
        match CompatibilityLink::observe(&link, &target)? {
            CompatibilityLink::Current | CompatibilityLink::Occupied => Ok(()),
            CompatibilityLink::Absent | CompatibilityLink::Other(_) => {
                self.install_link(&ledger, directory, &link, &target)
            },
        }
    }

    fn verify_link(&self, context: &WorktreeContext) -> io::Result<()> {
        if context.worktree_kind() == WorktreeKind::Main {
            return Ok(());
        }
        let (link, target) = self.link_paths(
            &context.ledger_directory(),
            context.administrative_directory(),
        )?;
        if matches!(
            CompatibilityLink::observe(&link, &target)?,
            CompatibilityLink::Current
        ) {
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

    fn link_paths(&self, ledger: &Path, registration: &Path) -> io::Result<(PathBuf, PathBuf)> {
        let link = ledger.join(LINKED).join(
            registration
                .file_name()
                .ok_or_else(|| io::Error::other("missing registration name"))?,
        );
        let target = self.relative_target()?;
        Ok((link, target))
    }

    fn install_link(
        &self,
        ledger: &Path,
        directory: &Path,
        link: &Path,
        target: &Path,
    ) -> io::Result<()> {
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

    /// Keep newer destination files. The source identity makes an interrupted merge retryable.
    fn take_files(
        &self,
        source: &Self,
        saved: &CheckoutIdentity,
        held: impl Fn(WorktreeId) -> bool,
    ) -> io::Result<()> {
        self.check_directory()?;
        source.check_directory()?;
        if missing(&self.0) {
            fs::create_dir_all(
                self.0
                    .parent()
                    .ok_or_else(|| io::Error::other("missing checkout parent"))?,
            )?;
            return fs::rename(&source.0, &self.0);
        }
        let identity = self.identity_path();
        if !missing(&identity) && self.read(WorktreeKind::Linked)?.id != saved.id {
            if held(saved.id) {
                return Err(io::Error::other(
                    "an open reservation holds the previous identity",
                ));
            }
            return fs::remove_dir_all(&source.0);
        }
        for item in fs::read_dir(&source.0)? {
            let item = item?;
            if item.file_name() == IDENTITY {
                continue;
            }
            let target = self.0.join(item.file_name());
            if !item.file_type()?.is_file() {
                return Err(io::Error::other("unexpected checkout file"));
            }
            if missing(&target) {
                fs::rename(item.path(), target)?;
            } else {
                fs::remove_file(item.path())?;
            }
        }
        if missing(&identity) {
            fs::rename(source.identity_path(), identity)?;
        } else {
            fs::remove_file(source.identity_path())?;
        }
        fs::remove_dir(&source.0)
    }
}

impl EntryIndex {
    fn repair_links(&self, common: &Path, held: &impl Fn(WorktreeId) -> bool) -> HashSet<PathBuf> {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let mut blocked = HashSet::new();
        let mut protected = HashSet::new();
        for (directory, registration) in &self.registrations {
            if self
                .repair_link(&ledger, directory, *registration, held)
                .is_err()
            {
                blocked.insert(directory.clone());
                protected.insert(registration.time());
            }
        }
        if let Ok(items) = children(&ledger.join(LINKED)) {
            for item in items.flatten() {
                let directory = common.join(LINKED).join(item.file_name());
                if !self.registrations.contains_key(&directory)
                    && item.file_type().is_ok_and(|kind| kind.is_symlink())
                    && missing(&directory.join("commondir"))
                {
                    drop(fs::remove_file(item.path()));
                }
            }
        }
        for (time, entries) in &self.candidates {
            if protected.contains(time) {
                continue;
            }
            for entry in entries {
                if entry.check_directory().is_ok()
                    && let Ok(saved) = entry.read(WorktreeKind::Linked)
                    && Registration::from_entry(&ledger, &entry.0)
                        .is_some_and(|old| old.mark() == saved.mark)
                    && !held(saved.id)
                {
                    drop(fs::remove_dir_all(&entry.0));
                }
            }
        }
        blocked
    }

    fn repair_link(
        &self,
        ledger: &Path,
        directory: &Path,
        registration: Registration,
        held: &impl Fn(WorktreeId) -> bool,
    ) -> io::Result<()> {
        let entry = CheckoutEntry(registration.entry(ledger));
        let (link, target) = entry.link_paths(ledger, directory)?;
        let state = CompatibilityLink::observe(&link, &target)?;
        entry.check_directory()?;
        if matches!(state, CompatibilityLink::Occupied) {
            let source = CheckoutEntry(link.clone());
            if fs::read_dir(&link)?.next().is_none() {
                fs::remove_dir(&link)?;
            } else {
                let saved = source.read(WorktreeKind::Linked)?;
                if saved.mark != registration.mark() {
                    return Err(io::Error::other(
                        "the old checkout has a different birth mark",
                    ));
                }
                entry.take_files(&source, &saved, held)?;
            }
        }
        if missing(&entry.identity_path())
            && missing(&directory.join(WORKTREE_ID_FILE_NAME))
            && matches!(
                self.restore(directory, registration, &entry, &state)?,
                RecordedIdentity::Absent
            )
        {
            if matches!(state, CompatibilityLink::Other(_)) {
                fs::remove_file(link)?;
            }
            return Ok(());
        }
        if !matches!(state, CompatibilityLink::Current) {
            entry.install_link(ledger, directory, &link, &target)?;
        }
        Ok(())
    }

    fn restore(
        &self,
        directory: &Path,
        registration: Registration,
        entry: &CheckoutEntry,
        state: &CompatibilityLink,
    ) -> io::Result<RecordedIdentity> {
        if !missing(&entry.identity_path()) || !missing(&directory.join(WORKTREE_ID_FILE_NAME)) {
            return Err(io::Error::other(
                "the checkout identity changed. Run the command again.",
            ));
        }
        let Some(candidates) = self.candidates.get(&registration.time()) else {
            return Ok(RecordedIdentity::Absent);
        };
        let path = directory.join("commondir");
        if self.registrations.get(directory) != Some(&registration)
            || Registration::linked(&path)? != registration
        {
            return Err(io::Error::other(
                "the registration changed. Run the command again.",
            ));
        }
        let unique = self.counts.get(&registration.time()) == Some(&1);
        if let [source] = candidates.as_slice()
            && unique
            && let CompatibilityLink::Other(target) = state
            && *target == source.relative_target()?
        {
            source.check_directory()?;
            let mut saved = source.read(WorktreeKind::Linked)?;
            if let (
                BirthMark::LinkedWholeSecond { seconds: old, .. },
                BirthMark::LinkedWholeSecond { seconds, .. },
            ) = (saved.mark, registration.mark())
                && old == seconds
                && saved.mark != registration.mark()
            {
                saved.mark = registration.mark();
                source.publish(&saved).map_err(io::Error::other)?;
            }
            if saved.mark != registration.mark() {
                return Err(io::Error::other(
                    "the copied identity has a different birth mark",
                ));
            }
            entry.take_files(source, &saved, |_| true)?;
            return Ok(RecordedIdentity::Present(saved.id));
        }
        Err(Self::ambiguous_copy(directory, candidates, unique, state))
    }

    fn ambiguous_copy(
        directory: &Path,
        candidates: &[CheckoutEntry],
        unique: bool,
        state: &CompatibilityLink,
    ) -> io::Error {
        let path = directory.join("commondir");
        let quote = |path: &Path| coordination_identity::shell_quote(&path.to_string_lossy());
        let mut message = format!("Cannot identify the copy at {}.", path.display());
        for candidate in candidates {
            let id = candidate
                .check_directory()
                .and_then(|()| candidate.read(WorktreeKind::Linked))
                .map_or_else(|error| error.to_string(), |saved| saved.id.to_string());
            message.push_str(&format!(
                " Candidate {} has identity {id}.",
                candidate.0.display()
            ));
        }
        if unique
            && let [candidate] = candidates
            && !matches!(state, CompatibilityLink::Occupied)
            && let Ok(target) = candidate.relative_target()
            && let Some(ledger) = candidate.0.parent().and_then(Path::parent)
            && let Some(name) = directory.file_name()
        {
            let link = ledger.join(LINKED).join(name);
            message.push_str(&format!(" To restore that identity, run `mkdir -p {} && ln -sfn {} {}`. Then run the command again.", quote(&ledger.join(LINKED)), quote(&target), quote(&link)));
        }
        message.push_str(&format!(
            " For a new identity, run `touch {}`. Then run the command again.",
            quote(&path)
        ));
        io::Error::other(message)
    }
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
            let blocked = CheckoutEntry::repair_all(
                &common,
                registrations
                    .iter()
                    .map(|(context, id, mark)| super::ResolvedCheckout {
                        context,
                        id: *id,
                        registration: *mark,
                    }),
                |_| false,
            );
            assert!(blocked.is_empty());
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
            assert_eq!(entry.read(context.worktree_kind())?.id, *id);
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
            let blocked = CheckoutEntry::repair_all(
                context.common_git_directory(),
                std::iter::once(super::ResolvedCheckout {
                    context: &context,
                    id,
                    registration: Registration::Main,
                }),
                |_| false,
            );
            assert!(blocked.is_empty());
        };
        let ((), steps) = sync_tests::record(&entry.0, Some(SyncStep::File), repair);
        assert_eq!(steps, [SyncStep::File]);
        assert_eq!(fs::read_to_string(&git)?.trim(), id.to_string());
        let ((), steps) = sync_tests::record(&entry.0, Some(SyncStep::Directory), repair);
        assert_eq!(steps, [SyncStep::File, SyncStep::Directory]);
        assert_eq!(fs::read_to_string(&git)?.trim(), id.to_string());
        assert_eq!(entry.read(context.worktree_kind())?.id, id);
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
