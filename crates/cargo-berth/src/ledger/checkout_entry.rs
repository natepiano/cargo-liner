//! The ledger files of one checkout.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::constants::LEDGER_DIRECTORY_NAME;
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
    #[serde(skip)]
    Missing,
    Main,
    Linked {
        seconds:     i64,
        nanoseconds: u32,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CheckoutIdentity {
    id:   WorktreeId,
    mark: BirthMark,
}

impl BirthMark {
    const fn usable(self) -> bool {
        !matches!(self, Self::Missing | Self::Linked { nanoseconds: 0, .. })
    }

    pub(super) fn read(directory: &Path, kind: WorktreeKind) -> io::Result<Self> {
        if kind == WorktreeKind::Main {
            return Ok(Self::Main);
        }
        let metadata = match fs::metadata(directory.join("commondir")) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::Missing),
            result => result?,
        };
        if !metadata.is_file() {
            return Err(io::Error::other("commondir must be a file"));
        }
        Ok(Self::Linked {
            seconds:     metadata.mtime(),
            nanoseconds: u32::try_from(metadata.mtime_nsec()).map_err(io::Error::other)?,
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

    pub(super) fn recover(
        directory: &Path,
        kind: WorktreeKind,
        mark: BirthMark,
    ) -> io::Result<WorktreeId> {
        if !mark.usable() {
            return Ok(WorktreeId::new());
        }
        let common = match kind {
            WorktreeKind::Main => directory,
            WorktreeKind::Linked => directory
                .ancestors()
                .nth(2)
                .ok_or_else(|| io::Error::other("missing common Git directory"))?,
        };
        let entry = Self::new(&common.join(LEDGER_DIRECTORY_NAME), directory, kind);
        match entry.read(kind) {
            Ok(saved) if saved.mark == mark => Ok(saved.id),
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(WorktreeId::new()),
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
        if let Ok(files) = fs::read_dir(&entry.0) {
            for file in files.flatten() {
                let name = file.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("bash-") && name.ends_with(".json") && file.path() != baseline {
                    drop(fs::remove_file(file.path()));
                }
            }
        }
        publication::publish_record(&entry.0.join(IDENTITY), &CheckoutIdentity { id, mark });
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
