//! Resolve the files of one checkout for integration tests.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::io::Result as IoResult;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;

use super::birth_mark::BirthMark;
use super::birth_mark::Registration;
use super::checkout_names;
use super::checkout_names::COORDINATION_RUN_MARKER_FILE_NAME;
use super::checkout_names::IDENTITY;
use super::checkout_names::LEDGER_DIRECTORY_NAME;
use super::checkout_names::LEGACY_BASELINE;
use super::checkout_names::MAIN;
use super::checkout_names::WORKTREE_ID_FILE_NAME;

/// Both storage locations for one fixture checkout.
pub(crate) struct CheckoutFiles {
    pub(crate) identity:        PathBuf,
    pub(crate) legacy_identity: PathBuf,
    pub(crate) legacy_marker:   PathBuf,
    pub(crate) legacy_baseline: PathBuf,
    mark:                       BirthMark,
}

#[derive(Deserialize)]
struct EntryIdentity {
    id: String,
}

impl CheckoutFiles {
    /// Seed the same identity record that the checkout uses in normal operation.
    pub(crate) fn write_id(&self, id: &str) -> io::Result<()> {
        let mark = self.mark;
        let entry = self
            .identity
            .parent()
            .ok_or_else(|| io::Error::other("missing entry"))?;
        fs::create_dir_all(entry)?;
        fs::write(
            &self.identity,
            serde_json::to_vec(&serde_json::json!({"id": id, "mark": mark}))?,
        )
    }

    /// Start with the real directory and Git identity that install 27 uses.
    pub(crate) fn prepare_install_27(&self, root: &Path) -> IoResult<PathBuf> {
        let id = "00000000-0000-7000-8000-000000000123";
        self.write_id(id)?;
        self.move_to_install_27(root, "saved")
    }

    pub(crate) fn move_to_install_27(&self, root: &Path, baseline: &str) -> IoResult<PathBuf> {
        fs::write(&self.legacy_identity, self.entry_id()?)?;
        fs::write(self.baseline()?, baseline)?;
        let name = self
            .legacy_identity
            .parent()
            .and_then(Path::file_name)
            .ok_or(ErrorKind::InvalidInput)?;
        let parent = root.join(".git/cargo-berth/worktrees");
        fs::create_dir_all(&parent)?;
        let old = parent.join(name);
        fs::rename(self.identity.parent().ok_or(ErrorKind::InvalidInput)?, &old)?;
        Ok(old)
    }

    pub(crate) fn entry_id(&self) -> io::Result<String> {
        let saved: EntryIdentity = serde_json::from_slice(&fs::read(&self.identity)?)?;
        Ok(saved.id)
    }

    pub(crate) fn marker(&self) -> io::Result<PathBuf> {
        Ok(self
            .identity
            .with_file_name(checkout_names::marker(self.entry_id()?)))
    }

    pub(crate) fn baseline(&self) -> io::Result<PathBuf> {
        Ok(self
            .identity
            .with_file_name(checkout_names::baseline(self.entry_id()?)))
    }
}

pub(crate) fn main_marker(root: &Path) -> IoResult<PathBuf> {
    for_admin(&root.join(".git"))?.marker()
}

pub(crate) fn main_identity_path() -> PathBuf {
    Path::new(".git")
        .join(LEDGER_DIRECTORY_NAME)
        .join(MAIN)
        .join(IDENTITY)
}

/// Resolve linked paths from the Git locator before a test changes it.
pub(crate) fn for_admin(admin: &Path) -> io::Result<CheckoutFiles> {
    let (mark, common) = match fs::read_to_string(admin.join("commondir")) {
        Ok(relative) => (
            Registration::linked(&admin.join("commondir"))?,
            admin.join(relative.trim()).canonicalize()?,
        ),
        Err(error) if error.kind() == ErrorKind::NotFound && !admin.join("gitdir").is_file() => {
            (Registration::Main, admin.to_owned())
        },
        Err(error) => return Err(error),
    };
    let entry = mark.entry(&common.join(LEDGER_DIRECTORY_NAME));
    Ok(CheckoutFiles {
        mark:            mark.mark(),
        identity:        entry.join(IDENTITY),
        legacy_identity: admin.join(WORKTREE_ID_FILE_NAME),
        legacy_marker:   admin.join(COORDINATION_RUN_MARKER_FILE_NAME),
        legacy_baseline: admin.join(LEGACY_BASELINE),
    })
}
