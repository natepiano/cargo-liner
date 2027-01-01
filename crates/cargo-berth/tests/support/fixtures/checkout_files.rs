//! Resolve the files of one checkout for integration tests.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;

use super::birth_mark::BirthMark;
use super::checkout_names;
use super::checkout_names::COORDINATION_RUN_MARKER_FILE_NAME;
use super::checkout_names::IDENTITY;
use super::checkout_names::LEDGER_DIRECTORY_NAME;
use super::checkout_names::LEGACY_BASELINE;
use super::checkout_names::LINKED;
use super::checkout_names::MAIN;
use super::checkout_names::WORKTREE_ID_FILE_NAME;

/// Both storage locations for one fixture checkout.
pub(crate) struct CheckoutFiles {
    pub(crate) identity:        PathBuf,
    pub(crate) legacy_identity: PathBuf,
    pub(crate) legacy_marker:   PathBuf,
    pub(crate) legacy_baseline: PathBuf,
    registration:               Registration,
}

enum Registration {
    Main,
    Linked,
}

#[derive(Deserialize)]
struct EntryIdentity {
    id: String,
}

impl CheckoutFiles {
    /// Seed the same identity record that the checkout uses in normal operation.
    pub(crate) fn write_id(&self, id: &str) -> io::Result<()> {
        let mark = match self.registration {
            Registration::Main => BirthMark::Main,
            Registration::Linked => {
                BirthMark::linked(&self.legacy_identity.with_file_name("commondir"))?
            },
        };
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

    pub(crate) fn entry_id(&self) -> io::Result<String> { read_entry_id(&self.identity) }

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

pub(crate) fn read_entry_id(path: &Path) -> io::Result<String> {
    let saved: EntryIdentity = serde_json::from_slice(&fs::read(path)?)?;
    Ok(saved.id)
}

pub(crate) fn main_identity_path() -> PathBuf {
    Path::new(".git")
        .join(LEDGER_DIRECTORY_NAME)
        .join(MAIN)
        .join(IDENTITY)
}

/// Resolve linked paths from the Git locator before a test changes it.
pub(crate) fn for_admin(admin: &Path) -> io::Result<CheckoutFiles> {
    let (registration, entry) = match fs::read_to_string(admin.join("commondir")) {
        Ok(relative) => (
            Registration::Linked,
            admin
                .join(relative.trim())
                .join(LEDGER_DIRECTORY_NAME)
                .join(LINKED)
                .join(
                    admin
                        .file_name()
                        .ok_or_else(|| io::Error::other("missing checkout name"))?,
                ),
        ),
        Err(error) if error.kind() == ErrorKind::NotFound && !admin.join("gitdir").is_file() => (
            Registration::Main,
            admin.join(LEDGER_DIRECTORY_NAME).join(MAIN),
        ),
        Err(error) => return Err(error),
    };
    Ok(CheckoutFiles {
        registration,
        identity: entry.join(IDENTITY),
        legacy_identity: admin.join(WORKTREE_ID_FILE_NAME),
        legacy_marker: admin.join(COORDINATION_RUN_MARKER_FILE_NAME),
        legacy_baseline: admin.join(LEGACY_BASELINE),
    })
}
