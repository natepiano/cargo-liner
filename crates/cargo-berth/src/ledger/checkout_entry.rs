//! The ledger files of one checkout.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::constants::LEDGER_DIRECTORY_NAME;
use super::error::LedgerError;
use super::identity;
use super::publication;
use super::worktree_context::WorktreeContext;
use crate::ids::CoordinationRunId;
use crate::ids::WorktreeId;
use crate::ids::WorktreeKind;

const LINKED: &str = "worktrees";
const ENDED: &str = "ended-worktrees";
const IDENTITY: &str = "identity.json";
const RUN: &str = "run-id";

/// The ledger directory for a checkout.
pub(crate) struct CheckoutEntry(PathBuf);

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
enum BirthMark {
    Main,
    Linked { seconds: i64, nanoseconds: u32 },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckoutIdentity {
    id:   WorktreeId,
    mark: BirthMark,
}

/// The publication that follows successful creation of the Git identity file.
pub(super) enum IdentityPublication {
    Current,
    Create(CheckoutEntry, CheckoutIdentity),
    Replace(CheckoutEntry, CheckoutIdentity, WorktreeId),
}

impl IdentityPublication {
    pub(super) fn publish(self) {
        match self {
            Self::Current => {},
            Self::Create(entry, identity) => entry.write(&identity),
            Self::Replace(entry, identity, previous) => {
                // Only the next locked pass can decide whether the previous owner has open work.
                if entry.archive(previous).is_ok() {
                    entry.write(&identity);
                }
            },
        }
    }
}

impl BirthMark {
    fn read(directory: &Path, kind: WorktreeKind) -> io::Result<Self> {
        if kind == WorktreeKind::Main {
            return Ok(Self::Main);
        }
        let metadata = fs::metadata(directory.join("commondir"))?;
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

    pub(crate) fn baseline(&self) -> PathBuf { self.0.join("bash.json") }

    pub(crate) fn prepare(&self) -> io::Result<()> { fs::create_dir_all(&self.0) }

    pub(super) fn publish_run(&self, run: CoordinationRunId) {
        if self.prepare().is_ok() {
            publication::publish_bytes(&self.0.join(RUN), format!("{run}\n").as_bytes());
        }
    }

    pub(super) fn remove_run(&self) { drop(fs::remove_file(self.0.join(RUN))); }

    fn read(&self, kind: WorktreeKind) -> io::Result<CheckoutIdentity> {
        let identity: CheckoutIdentity = serde_json::from_slice(&fs::read(self.0.join(IDENTITY))?)?;
        match (kind, identity.mark) {
            (WorktreeKind::Main, BirthMark::Main)
            | (
                WorktreeKind::Linked,
                BirthMark::Linked {
                    nanoseconds: 0..=999_999_999,
                    ..
                },
            ) => Ok(identity),
            _ => Err(io::Error::other("invalid checkout birth mark")),
        }
    }

    fn write(&self, identity: &CheckoutIdentity) {
        if self.prepare().is_ok() {
            publication::publish_record(&self.0.join(IDENTITY), identity);
        }
    }

    pub(super) fn recover(
        directory: &Path,
        kind: WorktreeKind,
    ) -> io::Result<(WorktreeId, IdentityPublication)> {
        let mark = match BirthMark::read(directory, kind) {
            Ok(mark) => mark,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok((WorktreeId::new(), IdentityPublication::Current));
            },
            Err(error) => return Err(error),
        };
        let common = match kind {
            WorktreeKind::Main => directory,
            WorktreeKind::Linked => directory
                .ancestors()
                .nth(2)
                .ok_or_else(|| io::Error::other("missing common Git directory"))?,
        };
        let entry = Self::new(&common.join(LEDGER_DIRECTORY_NAME), directory, kind);
        let fresh = || CheckoutIdentity {
            id: WorktreeId::new(),
            mark,
        };
        match entry.read(kind) {
            Ok(saved) if saved.mark == mark => Ok((saved.id, IdentityPublication::Current)),
            Ok(saved) => {
                let identity = fresh();
                Ok((
                    identity.id,
                    IdentityPublication::Replace(entry, identity, saved.id),
                ))
            },
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let identity = fresh();
                Ok((identity.id, IdentityPublication::Create(entry, identity)))
            },
            Err(error) => Err(error),
        }
    }

    fn archive(&self, id: WorktreeId) -> io::Result<()> {
        let ledger = self
            .0
            .ancestors()
            .nth(2)
            .ok_or_else(|| io::Error::other("missing ledger directory"))?;
        let ended = ledger.join(ENDED);
        fs::create_dir_all(&ended)?;
        fs::rename(&self.0, ended.join(id.to_string()))
    }

    fn retire(&self, id: WorktreeId, open: &HashSet<WorktreeId>) -> io::Result<()> {
        if open.contains(&id) {
            self.archive(id)
        } else {
            fs::remove_dir_all(&self.0)
        }
    }

    pub(crate) fn repair(context: &WorktreeContext, id: WorktreeId, open: &HashSet<WorktreeId>) {
        Self::for_context(context).repair_identity(
            context.administrative_directory(),
            context.worktree_kind(),
            id,
            open,
        );
    }

    fn repair_identity(
        &self,
        directory: &Path,
        kind: WorktreeKind,
        id: WorktreeId,
        open: &HashSet<WorktreeId>,
    ) {
        let Ok(mark) = BirthMark::read(directory, kind) else {
            return;
        };
        match self.read(kind) {
            Ok(saved) if saved.id == id && saved.mark == mark => return,
            Err(error) if error.kind() != ErrorKind::NotFound => return,
            Ok(saved)
                if saved.mark != mark && saved.id != id && self.retire(saved.id, open).is_err() =>
            {
                return;
            },
            _ => {},
        }
        self.write(&CheckoutIdentity { id, mark });
    }

    fn folders(parent: &Path) -> impl Iterator<Item = fs::DirEntry> {
        fs::read_dir(parent)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|item| item.file_type().is_ok_and(|kind| kind.is_dir()))
    }

    pub(crate) fn sweep(
        common: &Path,
        open: &HashSet<WorktreeId>,
        checked: &HashSet<&Path>,
        has_unavailable_roots: bool,
    ) {
        let ledger = common.join(LEDGER_DIRECTORY_NAME);
        let mut retained = HashSet::new();
        if has_unavailable_roots {
            // Git can retain a locked or prunable registration without a checkout root.
            for folder in Self::folders(&common.join(LINKED)) {
                let directory = folder.path();
                if checked.contains(directory.as_path()) {
                    continue;
                }
                match identity::read_worktree_identity(&directory) {
                    Ok(id) => Self::new(&ledger, &directory, WorktreeKind::Linked).repair_identity(
                        &directory,
                        WorktreeKind::Linked,
                        id,
                        open,
                    ),
                    Err(LedgerError::Io(error)) if error.cause().kind() == ErrorKind::NotFound => {
                        continue;
                    },
                    Err(_) => {},
                }
                retained.insert(directory);
            }
        }
        for folder in Self::folders(&ledger.join(LINKED)) {
            let directory = common.join(LINKED).join(folder.file_name());
            if checked.contains(directory.as_path()) || retained.contains(&directory) {
                continue;
            }
            let entry = Self(folder.path());
            let Ok(saved) = entry.read(WorktreeKind::Linked) else {
                continue;
            };
            match fs::symlink_metadata(&directory) {
                Err(error) if error.kind() == ErrorKind::NotFound => {},
                Ok(metadata) if metadata.is_dir() => {
                    let Ok(mark) = BirthMark::read(&directory, WorktreeKind::Linked) else {
                        continue;
                    };
                    if mark == saved.mark {
                        continue;
                    }
                },
                _ => continue,
            }
            drop(entry.retire(saved.id, open));
        }
        for folder in Self::folders(&ledger.join(ENDED)) {
            if let Ok(id) = folder.file_name().to_string_lossy().parse::<WorktreeId>()
                && !open.contains(&id)
                && Self(folder.path())
                    .read(WorktreeKind::Linked)
                    .is_ok_and(|saved| saved.id == id)
            {
                drop(fs::remove_dir_all(folder.path()));
            }
        }
    }
}
