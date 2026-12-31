//! The ledger files of one checkout.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::constants::COORDINATION_RUN_MARKER_ENTRY_PREFIX;
use super::constants::LEDGER_DIRECTORY_NAME;
use super::error::LedgerError;
use super::identity;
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

#[derive(Deserialize, Serialize)]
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
        let identity: CheckoutIdentity = serde_json::from_slice(&fs::read(self.0.join(IDENTITY))?)?;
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

    /// The registry can use a saved identity without creating the Git file.
    pub(crate) fn saved_identity(
        directory: &Path,
        kind: WorktreeKind,
    ) -> Result<Option<WorktreeId>, LedgerError> {
        Self::recover(directory, kind, BirthMark::read(directory, kind)?)
    }

    pub(super) fn recover(
        directory: &Path,
        kind: WorktreeKind,
        mark: BirthMark,
    ) -> Result<Option<WorktreeId>, LedgerError> {
        if !mark.usable() {
            return Ok(None);
        }
        let common = match kind {
            WorktreeKind::Main => directory,
            WorktreeKind::Linked => directory.ancestors().nth(2).ok_or_else(|| {
                LedgerError::io(
                    "locate the checkout entry",
                    directory,
                    io::Error::other("missing common Git directory"),
                )
            })?,
        };
        let entry = Self::new(&common.join(LEDGER_DIRECTORY_NAME), directory, kind);
        match entry.read(kind) {
            Ok(saved) if saved.mark == mark => Ok(Some(saved.id)),
            Err(error) if error.kind() != ErrorKind::NotFound => Err(LedgerError::io(
                "read the checkout entry",
                &entry.0.join(IDENTITY),
                error,
            )),
            _ => Ok(None),
        }
    }

    /// Only the complete pass holds the ledger lock for these repairs.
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
        if entry
            .read(kind)
            .is_ok_and(|saved| saved.id == registered && saved.mark == mark)
        {
            return;
        }
        // Git can replace a registration after the registry scan.
        let Ok(id) = identity::read_worktree_identity(directory) else {
            return;
        };
        if BirthMark::read(directory, kind).ok() != Some(mark) || entry.prepare().is_err() {
            return;
        }
        let baseline = entry.baseline(id);
        let marker = entry.run_marker(id);
        for path in entry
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
        publication::publish_record(&entry.0.join(IDENTITY), &CheckoutIdentity { id, mark });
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

    use super::CheckoutEntry;
    use super::WorktreeContext;
    use super::identity;
    use crate::ids::WorktreeId;
    use crate::ids::WorktreeKind;
    use crate::ledger::test_support;

    #[test]
    fn repair_keeps_only_the_current_baseline_and_marker() -> Result<(), Box<dyn Error>> {
        let root = test_support::scratch_repository();
        let context = WorktreeContext::discover(root.path())?;
        let directory = context.administrative_directory();
        let id = identity::worktree_identity(directory, WorktreeKind::Main)?.id;
        let old = WorktreeId::new();
        let entry = CheckoutEntry::for_context(&context);
        entry.prepare()?;
        for checkout in [old, id] {
            fs::write(entry.baseline(checkout), "baseline")?;
            fs::write(entry.run_marker(checkout), "marker")?;
        }
        CheckoutEntry::repair(&context, id);
        assert!(!entry.baseline(old).try_exists()?);
        assert!(!entry.run_marker(old).try_exists()?);
        assert_eq!(fs::read_to_string(entry.baseline(id))?, "baseline");
        assert_eq!(fs::read_to_string(entry.run_marker(id))?, "marker");
        Ok(())
    }
}
