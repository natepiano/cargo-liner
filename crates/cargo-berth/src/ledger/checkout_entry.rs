//! The ledger files of one checkout.

use std::fs;
use std::fs::File;
use std::io;
use std::io::BufReader;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::birth_mark::BirthMark;
use super::checkout_names;
use super::checkout_names::IDENTITY;
use super::checkout_names::LINKED;
use super::checkout_names::MAIN;
use super::constants::COORDINATION_RUN_MARKER_ENTRY_PREFIX;
use super::constants::LEDGER_DIRECTORY_NAME;
use super::constants::LEGACY_BASELINE;
use super::constants::WORKTREE_ID_FILE_NAME;
use super::error::LedgerError;
use super::identity::CheckoutIdentityObservation;
use super::identity::RecordedIdentity;
use super::publication;
use super::renamed_entry::DisplacedEntries;
use super::worktree_context::WorktreeContext;
use crate::ids::WorktreeId;
use crate::ids::WorktreeKind;

/// The ledger directory for a checkout.
pub(crate) struct CheckoutEntry(pub(super) PathBuf);

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckoutIdentity {
    pub(super) id:   WorktreeId,
    pub(super) mark: BirthMark,
}

impl BirthMark {
    pub(super) fn read(directory: &Path, kind: WorktreeKind) -> Result<Self, LedgerError> {
        if kind == WorktreeKind::Main {
            return Ok(Self::Main);
        }
        let path = directory.join("commondir");
        Self::linked(&path).map_err(LedgerError::io_at("read the checkout birth mark", &path))
    }
}

impl CheckoutEntry {
    pub(crate) fn for_context(context: &WorktreeContext) -> Self {
        Self::new(
            &context.ledger_directory(),
            context.administrative_directory(),
            context.worktree_kind(),
        )
    }

    pub(super) fn new(ledger: &Path, directory: &Path, kind: WorktreeKind) -> Self {
        match kind {
            WorktreeKind::Main => Self(ledger.join(MAIN)),
            WorktreeKind::Linked => Self(
                ledger
                    .join(LINKED)
                    .join(directory.file_name().unwrap_or_default()),
            ),
        }
    }

    pub(super) fn identity_path(&self) -> PathBuf { self.0.join(IDENTITY) }

    pub(crate) fn baseline(&self, id: WorktreeId) -> PathBuf {
        self.0.join(checkout_names::baseline(id))
    }

    pub(super) fn run_marker(&self, id: WorktreeId) -> PathBuf {
        self.0.join(checkout_names::marker(id))
    }

    pub(super) fn prepare(&self) -> io::Result<()> { fs::create_dir_all(&self.0) }

    pub(super) fn read(&self, kind: WorktreeKind) -> io::Result<CheckoutIdentity> {
        let file = File::open(self.identity_path())?;
        let identity: CheckoutIdentity = serde_json::from_reader(BufReader::new(file))?;
        match (kind, identity.mark) {
            (WorktreeKind::Main, BirthMark::Main)
            | (WorktreeKind::Linked, BirthMark::LinkedWholeSecond { .. })
            | (WorktreeKind::Linked, BirthMark::Linked { .. }) => Ok(identity),
            _ => Err(io::Error::other("invalid checkout birth mark")),
        }
    }

    pub(super) fn observe(
        common: &Path,
        directory: &Path,
        kind: WorktreeKind,
    ) -> Result<CheckoutIdentityObservation, LedgerError> {
        let mark = BirthMark::read(directory, kind)?;
        let entry = Self::new(&common.join(LEDGER_DIRECTORY_NAME), directory, kind);
        let failure =
            |error| LedgerError::io("read the checkout entry", &entry.identity_path(), error);
        let saved = match entry.read(kind) {
            Ok(saved) => saved,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(CheckoutIdentityObservation::Missing(mark));
            },
            Err(error) => return Err(failure(error)),
        };
        Ok(if saved.mark != mark {
            CheckoutIdentityObservation::DifferentRegistration {
                mark,
                previous: saved.mark,
            }
        } else {
            CheckoutIdentityObservation::Entry(saved.id)
        })
    }

    pub(super) fn create(
        context: &WorktreeContext,
        mark: BirthMark,
    ) -> Result<WorktreeId, LedgerError> {
        let entry = Self::for_context(context);
        let expected = CheckoutIdentity {
            id: WorktreeId::new(),
            mark,
        };
        let publication = entry.publish(context, &expected);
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

    /// The caller holds the ledger lock. Check the source again before cleanup.
    pub(crate) fn repair(context: &WorktreeContext, registered: WorktreeId) {
        let directory = context.administrative_directory();
        let kind = context.worktree_kind();
        let git = directory.join(WORKTREE_ID_FILE_NAME);
        let old = directory.join(LEGACY_BASELINE);
        if !git.is_file() && !old.is_file() {
            return;
        }
        let Ok(mark) = BirthMark::read(directory, kind) else {
            return;
        };
        let entry = Self::for_context(context);
        let expected = CheckoutIdentity {
            id: registered,
            mark,
        };
        let Ok(source) = RecordedIdentity::git(directory) else {
            return;
        };
        if let RecordedIdentity::Present(id) = source {
            if id != registered
                || entry.migrate(context, &expected).is_err()
                || entry.verify(context, &expected).is_err()
                || !matches!(RecordedIdentity::git(directory), Ok(RecordedIdentity::Present(now)) if now == registered)
            {
                return;
            }
            if fs::remove_file(&git).is_err() {
                return;
            }
            entry.remove_obsolete(id);
        }
        if old.is_file() && entry.read(kind).is_ok_and(|saved| saved == expected) {
            drop(entry.baseline_path(directory, registered));
        }
    }

    fn migrate(
        &self,
        context: &WorktreeContext,
        expected: &CheckoutIdentity,
    ) -> Result<(), LedgerError> {
        if let Ok(saved) = self.read(context.worktree_kind()) {
            if saved == *expected {
                publication::sync_existing(&self.0, &self.identity_path())
                    .map_err(LedgerError::Io)?;
                return self.sync_parents(context);
            }
            if saved.mark != expected.mark {
                DisplacedEntries::default().protect(context.common_git_directory(), saved.mark)?;
            }
        }
        self.publish(context, expected)
    }

    fn publish(
        &self,
        context: &WorktreeContext,
        identity: &CheckoutIdentity,
    ) -> Result<(), LedgerError> {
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
        publication::replace(&self.0, &path, &temporary, &bytes).map_err(LedgerError::Io)?;
        self.sync_parents(context)
    }

    fn sync_parents(&self, context: &WorktreeContext) -> Result<(), LedgerError> {
        for parent in self.0.ancestors().skip(1) {
            File::open(parent)
                .and_then(|file| file.sync_all())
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

    pub(crate) fn sweep(common: &Path) { DisplacedEntries::sweep(common); }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::os::unix::fs::MetadataExt;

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
    fn repair_keeps_only_the_current_baseline_and_marker() -> Result<(), Box<dyn Error>> {
        let root = test_support::scratch_repository();
        let context = WorktreeContext::discover(root.path())?;
        let entry = CheckoutEntry::for_context(&context);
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
        let repair = || CheckoutEntry::repair(&context, id);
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
