//! The ledger files of one checkout.

use std::fs;
use std::fs::File;
use std::io;
use std::io::BufReader;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;

use libc::O_NOFOLLOW;
use libc::O_NONBLOCK;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use super::constants::COORDINATION_RUN_MARKER_ENTRY_PREFIX;
use super::constants::LEDGER_DIRECTORY_NAME;
use super::constants::LEGACY_BASELINE;
use super::error::LedgerError;
use super::identity;
use super::identity::CheckoutIdentityObservation;
use super::publication;
use super::worktree_context::WorktreeContext;
use crate::ids::WorktreeId;
use crate::ids::WorktreeKind;

const LINKED: &str = "worktrees";
const IDENTITY: &str = "identity.json";

/// The ledger directory for a checkout.
pub(crate) struct CheckoutEntry(PathBuf);

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) enum BirthMark {
    Main,
    Linked { seconds: i64, nanoseconds: u32 },
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CheckoutIdentity {
    id:   WorktreeId,
    mark: BirthMark,
}

impl BirthMark {
    const fn usable(self) -> bool { !matches!(self, Self::Linked { nanoseconds: 0, .. }) }

    pub(super) fn read(directory: &Path, kind: WorktreeKind) -> Result<Self, LedgerError> {
        if kind == WorktreeKind::Main {
            return Ok(Self::Main);
        }
        let path = directory.join("commondir");
        let failure = |error| LedgerError::io("read the checkout birth mark", &path, error);
        let metadata = fs::metadata(&path).map_err(failure)?;
        if !metadata.is_file() {
            return Err(failure(io::Error::other("commondir must be a file")));
        }
        Ok(Self::Linked {
            seconds:     metadata.mtime(),
            nanoseconds: u32::try_from(metadata.mtime_nsec())
                .map_err(io::Error::other)
                .map_err(failure)?,
        })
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

    fn new(ledger: &Path, directory: &Path, kind: WorktreeKind) -> Self {
        match kind {
            WorktreeKind::Main => Self(ledger.join("main-worktree")),
            WorktreeKind::Linked => Self(
                ledger
                    .join(LINKED)
                    .join(directory.file_name().unwrap_or_default()),
            ),
        }
    }

    pub(crate) fn baseline(&self, id: WorktreeId) -> PathBuf {
        self.0.join(format!("bash-{id}.json"))
    }

    pub(super) fn run_marker(&self, id: WorktreeId) -> PathBuf {
        self.0
            .join(format!("{COORDINATION_RUN_MARKER_ENTRY_PREFIX}{id}"))
    }

    pub(crate) fn prepare(&self) -> io::Result<()> { fs::create_dir_all(&self.0) }

    fn read(&self, kind: WorktreeKind) -> io::Result<CheckoutIdentity> {
        let file = File::options()
            .read(true)
            .custom_flags(O_NOFOLLOW | O_NONBLOCK)
            .open(self.0.join(IDENTITY))?;
        let identity: CheckoutIdentity = serde_json::from_reader(BufReader::new(file))?;
        match (kind, identity.mark) {
            (WorktreeKind::Main, BirthMark::Main) => Ok(identity),
            (WorktreeKind::Linked, BirthMark::Linked { nanoseconds, .. })
                if nanoseconds < 1_000_000_000 =>
            {
                Ok(identity)
            },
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
            |error| LedgerError::io("read the checkout entry", &entry.0.join(IDENTITY), error);
        let saved = match entry.read(kind) {
            Ok(saved) => saved,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // A dangling directory link can also give NotFound.
                for path in entry.0.ancestors().take_while(|path| *path != common) {
                    match path.symlink_metadata() {
                        Ok(metadata) if metadata.is_dir() => break,
                        Ok(_) => return Err(failure(io::Error::other("expected a directory"))),
                        Err(error) if error.kind() == ErrorKind::NotFound => {},
                        Err(error) => return Err(failure(error)),
                    }
                }
                return Ok(CheckoutIdentityObservation::Missing(mark));
            },
            Err(error) => return Err(failure(error)),
        };
        Ok(if !mark.usable() {
            CheckoutIdentityObservation::UnknownBirthMark(mark)
        } else if saved.mark != mark {
            CheckoutIdentityObservation::DifferentRegistration(mark)
        } else {
            CheckoutIdentityObservation::Entry { id: saved.id, mark }
        })
    }

    /// The complete pass holds the ledger lock. Check the source again before cleanup.
    pub(crate) fn repair(context: &WorktreeContext, registered: WorktreeId) {
        let directory = context.administrative_directory();
        let kind = context.worktree_kind();
        let Ok(mark) = BirthMark::read(directory, kind) else {
            return;
        };
        if !mark.usable() {
            return;
        }
        let entry = Self::for_context(context);
        let expected = CheckoutIdentity {
            id: registered,
            mark,
        };
        let current = || {
            identity::read_worktree_identity(context).ok() == Some(registered)
                && BirthMark::read(directory, kind).ok() == Some(mark)
        };
        let old = directory.join(LEGACY_BASELINE);
        if entry
            .0
            .symlink_metadata()
            .is_ok_and(|metadata| !metadata.is_dir())
        {
            return;
        }
        let obsolete = entry.obsolete_files(registered);
        if obsolete.is_empty()
            && !old.is_file()
            && entry.read(kind).is_ok_and(|saved| saved == expected)
        {
            return;
        }
        // A stop after replacement can leave the new record visible before the sync.
        if !current()
            || entry.publish(context, &expected).is_err()
            || !entry.read(kind).is_ok_and(|saved| saved == expected)
            || !current()
        {
            return;
        }
        for path in obsolete {
            drop(fs::remove_file(path));
        }
        if old.is_file() {
            drop(entry.move_baseline(&old, &entry.baseline(registered)));
        }
    }

    fn publish(
        &self,
        context: &WorktreeContext,
        identity: &CheckoutIdentity,
    ) -> Result<(), LedgerError> {
        self.prepare()
            .map_err(LedgerError::io_at("create the checkout entry", &self.0))?;
        let path = self.0.join(IDENTITY);
        let temporary = path.with_extension(format!("{}.tmp", Uuid::now_v7()));
        let bytes = serde_json::to_vec(identity).map_err(|error| {
            LedgerError::io("encode the checkout identity", &path, error.into())
        })?;
        publication::replace(&self.0, &path, &temporary, &bytes).map_err(LedgerError::Io)?;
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

    fn obsolete_files(&self, id: WorktreeId) -> Vec<PathBuf> {
        let baseline = self.baseline(id);
        let marker = self.run_marker(id);
        self.files_matching(|name| {
            Self::is_baseline(name)
                || name
                    .strip_prefix(COORDINATION_RUN_MARKER_ENTRY_PREFIX)
                    .is_some_and(|id| id.parse::<WorktreeId>().is_ok())
        })
        .filter(|path| path != &baseline && path != &marker)
        .collect()
    }

    /// Never replace a baseline while a hook holds either file.
    pub(crate) fn move_baseline(&self, old: &Path, path: &Path) -> io::Result<()> {
        let mut options = File::options();
        options.read(true).custom_flags(O_NOFOLLOW | O_NONBLOCK);
        let source = options.open(old)?;
        source.try_lock()?;
        self.prepare()?;
        let destination = match options.open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return fs::rename(old, path),
            Err(error) => return Err(error),
        };
        destination.try_lock()?;
        fs::rename(old, path)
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

    pub(crate) fn sweep(common: &Path) {
        let Ok(entries) = fs::read_dir(common.join(LEDGER_DIRECTORY_NAME).join(LINKED)) else {
            return;
        };
        let registrations = common.join(LINKED);
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && fs::symlink_metadata(registrations.join(entry.file_name()))
                    .is_err_and(|error| error.kind() == ErrorKind::NotFound)
            {
                drop(fs::remove_dir_all(entry.path()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::fs::File;

    use super::CheckoutEntry;
    use super::WorktreeContext;
    use super::identity;
    use crate::ids::WorktreeId;
    use crate::ledger::WORKTREE_ID_FILE_NAME;
    use crate::ledger::publication::sync_tests;
    use crate::ledger::publication::sync_tests::SyncStep;
    use crate::ledger::test_support;

    #[test]
    fn repair_keeps_only_the_current_baseline_and_marker() -> Result<(), Box<dyn Error>> {
        let root = test_support::scratch_repository();
        let context = WorktreeContext::discover(root.path())?;
        let id = identity::worktree_identity(&context)?.id;
        let old = WorktreeId::new();
        let entry = CheckoutEntry::for_context(&context);
        entry.prepare()?;
        for checkout in [old, id] {
            fs::write(entry.baseline(checkout), "baseline")?;
            fs::write(entry.run_marker(checkout), "marker")?;
        }
        let admin = context.administrative_directory();
        let git = admin.join(WORKTREE_ID_FILE_NAME);
        let legacy = admin.join(super::LEGACY_BASELINE);
        fs::write(&legacy, "newer")?;
        let repair = || CheckoutEntry::repair(&context, id);
        let ((), steps) = sync_tests::record(&entry.0, Some(SyncStep::Directory), repair);
        assert_eq!(steps, [SyncStep::File, SyncStep::Directory]);
        assert_eq!(fs::read_to_string(&git)?.trim(), id.to_string());
        assert_eq!(fs::read_to_string(&legacy)?, "newer");
        assert!(entry.baseline(old).is_file());
        assert!(entry.run_marker(old).is_file());
        assert_eq!(entry.read(context.worktree_kind())?.id, id);

        // Resume with a visible entry and a hook that still holds the old file.
        let hook = File::open(&legacy)?;
        hook.try_lock()?;
        let ((), steps) = sync_tests::record(&entry.0, None, repair);
        assert_eq!(steps, [SyncStep::File, SyncStep::Directory]);
        assert!(!entry.baseline(old).try_exists()?);
        assert!(!entry.run_marker(old).try_exists()?);
        assert_eq!(fs::read_to_string(entry.baseline(id))?, "baseline");
        assert_eq!(fs::read_to_string(entry.run_marker(id))?, "marker");
        drop(hook);
        repair();
        assert!(!legacy.try_exists()?);
        assert_eq!(fs::read_to_string(entry.baseline(id))?, "newer");

        fs::remove_file(&git)?;
        assert_eq!(identity::read_worktree_identity(&context)?, id);
        assert!(!git.try_exists()?);
        Ok(())
    }
}
