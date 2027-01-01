//! The ledger files of one checkout.

use std::cell::OnceCell;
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

/// The ledger directory for a checkout.
pub(crate) struct CheckoutEntry(pub(super) PathBuf);

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CheckoutIdentity {
    id:   WorktreeId,
    mark: BirthMark,
}

enum MarkOwner {
    Only(PathBuf),
    Shared,
}

/// One registry observation or one locked pass shares the scan for missing links.
#[derive(Default)]
pub(crate) struct RegistrationMarks(OnceCell<io::Result<HashMap<PathBuf, MarkOwner>>>);

impl RegistrationMarks {
    /// Git can change the registrations before the lock. Include prunable checkouts here.
    fn read(ledger: &Path) -> io::Result<HashMap<PathBuf, MarkOwner>> {
        let mut registered = HashMap::new();
        let common = ledger
            .parent()
            .ok_or_else(|| io::Error::other("missing Git directory"))?;
        let parent = common.join(LINKED);
        let items = match fs::read_dir(&parent) {
            Ok(items) => items,
            Err(error) if error.kind() == ErrorKind::NotFound && missing(&parent) => {
                return Ok(registered);
            },
            Err(error) => return Err(error),
        };
        for item in items {
            let item = item?;
            if item.file_type()?.is_file() {
                continue;
            }
            let registration = item.path();
            let path = registration.join("commondir");
            let mark = match BirthMark::linked(&path) {
                Ok(mark) => mark,
                Err(error)
                    if error.kind() == ErrorKind::NotFound
                        && missing(&path)
                        && registration.is_dir() =>
                {
                    continue;
                },
                Err(error) => return Err(error),
            };
            registered
                .entry(mark.entry(ledger))
                .and_modify(|owner| *owner = MarkOwner::Shared)
                .or_insert(MarkOwner::Only(registration));
        }
        Ok(registered)
    }

    fn owners(&self, ledger: &Path) -> io::Result<&HashMap<PathBuf, MarkOwner>> {
        self.0
            .get_or_init(|| Self::read(ledger))
            .as_ref()
            .map_err(|error| io::Error::new(error.kind(), error.to_string()))
    }

    fn require_owner(&self, ledger: &Path, entry: &Path, registration: &Path) -> io::Result<()> {
        match self.owners(ledger)?.get(entry) {
            Some(MarkOwner::Only(owner)) if owner == registration => Ok(()),
            Some(MarkOwner::Shared) => {
                let path = registration.join("commondir");
                let quoted = coordination_identity::shell_quote(&path.to_string_lossy());
                Err(io::Error::other(format!(
                    "Two registrations have the same birth mark. Run `touch {quoted}` to give this checkout a new mark. Then run the command again."
                )))
            },
            Some(MarkOwner::Only(_)) | None => Err(io::Error::other(
                "The registration changed. Run the command again.",
            )),
        }
    }
}

impl BirthMark {
    pub(crate) fn checkout(self, context: &WorktreeContext) -> CheckoutEntry {
        CheckoutEntry(self.entry(&context.ledger_directory()))
    }

    pub(super) fn read(directory: &Path, kind: WorktreeKind) -> Result<Self, LedgerError> {
        if kind == WorktreeKind::Main {
            return Ok(Self::Main);
        }
        let path = directory.join("commondir");
        Self::linked(&path).map_err(LedgerError::io_at("read the checkout birth mark", &path))
    }
}

impl CheckoutEntry {
    pub(crate) fn for_context(context: &WorktreeContext) -> Result<Self, LedgerError> {
        let mark = BirthMark::read(context.administrative_directory(), context.worktree_kind())?;
        Self::owned(
            context.common_git_directory(),
            context.administrative_directory(),
            mark,
            &RegistrationMarks::default(),
        )
    }

    pub(super) fn owned(
        common: &Path,
        registration: &Path,
        mark: BirthMark,
        marks: &RegistrationMarks,
    ) -> Result<Self, LedgerError> {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let entry = Self(mark.entry(&ledger));
        if mark != BirthMark::Main {
            entry
                .check_owner(&ledger, registration, marks)
                .map_err(LedgerError::io_at(
                    "verify the checkout owner",
                    registration,
                ))?;
        }
        Ok(entry)
    }

    fn check_owner(
        &self,
        ledger: &Path,
        registration: &Path,
        marks: &RegistrationMarks,
    ) -> io::Result<()> {
        let (link, target) = self.link_paths(ledger, registration)?;
        match fs::read_link(&link) {
            Ok(current) if current == target => return Ok(()),
            Ok(_) => {},
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => {
            },
            Err(error) => return Err(error),
        }
        marks.require_owner(ledger, &self.0, registration)
    }

    pub(super) fn identity_path(&self) -> PathBuf { self.0.join(IDENTITY) }

    pub(crate) fn baseline(&self, id: WorktreeId) -> PathBuf {
        self.0.join(checkout_names::baseline(id))
    }

    pub(super) fn run_marker(&self, id: WorktreeId) -> PathBuf {
        self.0.join(checkout_names::marker(id))
    }

    pub(super) fn prepare(&self) -> io::Result<()> { fs::create_dir_all(&self.0) }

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
        mark: BirthMark,
    ) -> Result<WorktreeId, LedgerError> {
        let entry = Self(mark.entry(&context.ledger_directory()));
        let expected = CheckoutIdentity {
            id: WorktreeId::new(),
            mark,
        };
        let publication = entry
            .publish(&expected)
            .and_then(|()| entry.sync_parents(context));
        let published = publication.is_ok();
        if let Err(error) = publication.and_then(|()| entry.verify(context, &expected)) {
            if published
                || entry
                    .read(context.worktree_kind())
                    .is_ok_and(|saved| saved == expected)
            {
                drop(fs::remove_file(entry.identity_path()));
            }
            return Err(error);
        }
        drop(entry.link(context, &RegistrationMarks::default()));
        entry.remove_obsolete(expected.id);
        Ok(expected.id)
    }

    fn verify(
        &self,
        context: &WorktreeContext,
        expected: &CheckoutIdentity,
    ) -> Result<(), LedgerError> {
        let kind = context.worktree_kind();
        let path = self.identity_path();
        let failure = |error| LedgerError::io("verify the checkout identity", &path, error);
        if self.read(kind).map_err(failure)? != *expected
            || BirthMark::read(context.administrative_directory(), kind)? != expected.mark
        {
            return Err(failure(io::Error::other("checkout identity changed")));
        }
        Ok(())
    }

    /// The caller holds the ledger lock. Finish all links before the first entry sync.
    pub(crate) fn repair_all<'a>(
        common: &Path,
        checkouts: impl Iterator<Item = (&'a WorktreeContext, WorktreeId, BirthMark)>,
        held: impl Fn(WorktreeId) -> bool,
    ) {
        let marks = RegistrationMarks::default();
        let mut registered = HashSet::new();
        let mut pending = Vec::new();
        Self::move_legacy(common);
        for (context, id, mark) in checkouts {
            let entry = mark.checkout(context);
            let directory = context.administrative_directory();
            if mark != BirthMark::Main {
                registered.insert(entry.0.clone());
            }
            if entry.link(context, &marks).is_err() {
                continue;
            }
            let expected = CheckoutIdentity { id, mark };
            if directory.join(WORKTREE_ID_FILE_NAME).is_file() {
                pending.push((entry, context, expected));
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
        Self::sweep(common, &registered, &marks, held);
        pending.retain(|(entry, context, expected)| {
            Self::source_matches(context, expected) && entry.migrate(context, expected).is_ok()
        });
        let linked = pending
            .iter()
            .any(|(_, _, expected)| expected.mark != BirthMark::Main);
        if !pending.is_empty() && Self::sync_shared(common, linked).is_ok() {
            for (entry, context, expected) in pending {
                let directory = context.administrative_directory();
                if entry.verify_link(context).is_ok()
                    && entry.verify(context, &expected).is_ok()
                    && Self::source_matches(context, &expected)
                    && fs::remove_file(directory.join(WORKTREE_ID_FILE_NAME)).is_ok()
                {
                    entry.remove_obsolete(expected.id);
                    drop(entry.baseline_path(directory, expected.id));
                }
            }
        }
    }

    fn source_matches(context: &WorktreeContext, expected: &CheckoutIdentity) -> bool {
        let directory = context.administrative_directory();
        BirthMark::read(directory, context.worktree_kind()).ok() == Some(expected.mark)
            && matches!(RecordedIdentity::git(directory), Ok(RecordedIdentity::Present(id)) if id == expected.id)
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
            && id == expected.id
        {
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

    fn link(&self, context: &WorktreeContext, marks: &RegistrationMarks) -> io::Result<()> {
        if context.worktree_kind() == WorktreeKind::Linked {
            self.ensure_link(
                &context.ledger_directory(),
                context.administrative_directory(),
                marks,
            )?;
        }
        Ok(())
    }

    fn verify_link(&self, context: &WorktreeContext) -> io::Result<()> {
        if context.worktree_kind() == WorktreeKind::Main {
            return Ok(());
        }
        let ledger = context.ledger_directory();
        let (link, target) = self.link_paths(&ledger, context.administrative_directory())?;
        if fs::read_link(link)? != target {
            return Err(io::Error::other("the checkout link changed"));
        }
        Ok(())
    }

    fn link_paths(&self, ledger: &Path, registration: &Path) -> io::Result<(PathBuf, PathBuf)> {
        let link = ledger.join(LINKED).join(
            registration
                .file_name()
                .ok_or_else(|| io::Error::other("missing registration name"))?,
        );
        let target = Path::new("..").join(self.0.strip_prefix(ledger).map_err(io::Error::other)?);
        Ok((link, target))
    }

    fn ensure_link(
        &self,
        ledger: &Path,
        registration: &Path,
        marks: &RegistrationMarks,
    ) -> io::Result<()> {
        let (link, target) = self.link_paths(ledger, registration)?;
        match fs::read_link(&link) {
            Ok(current) if current == target => return Ok(()),
            Ok(_) => {},
            Err(error) if error.kind() == ErrorKind::NotFound => {},
            Err(error) => return Err(error),
        }
        marks.require_owner(ledger, &self.0, registration)?;
        let current = BirthMark::linked(&registration.join("commondir"))?;
        if current.entry(ledger) != self.0 {
            return Err(io::Error::other("the registration changed"));
        }
        let parent = ledger.join(LINKED);
        fs::create_dir_all(&parent)?;
        let temporary = parent.join(format!(".{}.tmp", Uuid::now_v7()));
        symlink(&target, &temporary)?;
        if let Err(error) = fs::rename(&temporary, &link) {
            drop(fs::remove_file(temporary));
            return Err(error);
        }
        Ok(())
    }

    /// Move only real directories. A directory at the old name also prevents link publication.
    fn move_legacy(common: &Path) {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let Ok(items) = fs::read_dir(ledger.join(LINKED)) else {
            return;
        };
        for item in items.flatten() {
            let Ok(kind) = item.file_type() else { continue };
            if kind.is_symlink() {
                if missing(&common.join(LINKED).join(item.file_name()).join("commondir")) {
                    drop(fs::remove_file(item.path()));
                }
                continue;
            }
            if kind.is_dir()
                && let Ok(saved) = Self(item.path()).read(WorktreeKind::Linked)
            {
                let target = saved.mark.entry(&ledger);
                if missing(&target) && fs::create_dir_all(ledger.join(CHECKOUTS)).is_ok() {
                    drop(fs::rename(item.path(), target));
                }
            }
        }
    }

    fn sweep(
        common: &Path,
        observed: &HashSet<PathBuf>,
        marks: &RegistrationMarks,
        held: impl Fn(WorktreeId) -> bool,
    ) {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let Ok(items) = fs::read_dir(ledger.join(CHECKOUTS)) else {
            return;
        };
        for item in items.flatten() {
            let entry = Self(item.path());
            if observed.contains(&entry.0) || !item.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Ok(owners) = marks.owners(&ledger) else {
                return;
            };
            if let Some(owner) = owners.get(&entry.0) {
                if let MarkOwner::Only(registration) = owner {
                    drop(entry.ensure_link(&ledger, registration, marks));
                }
                continue;
            }
            if let Ok(saved) = entry.read(WorktreeKind::Linked)
                && saved.mark.entry(&ledger) == entry.0
                && !held(saved.id)
            {
                drop(fs::remove_dir_all(entry.0));
            }
        }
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

    use super::BirthMark;
    use super::CheckoutEntry;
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
            let mark = BirthMark::linked(&path)?;
            let legacy = CheckoutEntry(context.ledger_directory().join(super::LINKED).join(name));
            legacy.prepare()?;
            fs::write(
                legacy.identity_path(),
                serde_json::to_vec(&super::CheckoutIdentity { id, mark })?,
            )?;
            registrations.push((context, id, mark));
        }
        let repair = || {
            CheckoutEntry::repair_all(
                &common,
                registrations
                    .iter()
                    .map(|(context, id, mark)| (context, *id, *mark)),
                |_| false,
            )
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
            CheckoutEntry::repair_all(
                context.common_git_directory(),
                std::iter::once((&context, id, BirthMark::Main)),
                |_| false,
            )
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
