//! A directory tree held in memory, so a fixture built once can start several cases.
//!
//! A test that runs the same scenario under several cases pays for the shared
//! setup in every case when each builds its own repository. `DirectorySnapshot`
//! captures what that setup left under one root and writes it back before each
//! case. Restoration starts no process, except to run each new cached hook one time.
//! Git records a linked worktree and its repository by absolute path, so a
//! snapshot is restored at the root it was captured from, unless
//! `DirectorySnapshot::replace_text` first rewrites each recorded path.

use std::collections::HashMap;
use std::fs;
use std::fs::File;
use std::fs::Permissions;
use std::hash::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::SystemTime;

use super::Registration;
use super::checkout_names;
use super::checkout_names::CHECKOUTS;
use super::checkout_names::LEDGER_DIRECTORY_NAME;
use super::checkout_names::MAIN;
use super::fixture_cache;
use super::fixture_command::FixtureCommand as Command;
use crate::git::CommandDeadlineExt as _;

/// The files, links and directories under one root, with each file's permissions.
#[derive(Debug, Eq, PartialEq)]
pub struct DirectorySnapshot {
    entries: Vec<SnapshotEntry>,
}

#[derive(Debug, Eq, PartialEq)]
enum RegistrationTime {
    Preserve(SystemTime, Registration),
    OrdinaryFile,
}

/// One path relative to a `DirectorySnapshot` root; a directory precedes its entries.
#[derive(Debug, Eq, PartialEq)]
enum SnapshotEntry {
    Directory(PathBuf),
    Link {
        path:   PathBuf,
        target: PathBuf,
    },
    File {
        path:         PathBuf,
        contents:     Vec<u8>,
        permissions:  Permissions,
        registration: RegistrationTime,
    },
}

impl DirectorySnapshot {
    /// Capture every file and directory under `root`.
    ///
    /// # Panics
    ///
    /// Panics when an entry cannot be read, or when `root` holds anything other
    /// than files, links and directories.
    #[must_use]
    pub fn capture(root: &Path) -> Self {
        let mut entries = Vec::new();
        Self::capture_directory(root, Path::new(""), &mut entries);
        Self { entries }
    }

    fn capture_directory(root: &Path, relative: &Path, entries: &mut Vec<SnapshotEntry>) {
        for entry in fs::read_dir(root.join(relative)).expect("snapshot directory should read") {
            let entry = entry.expect("snapshot entry should read");
            let path = relative.join(entry.file_name());
            let file_type = entry.file_type().expect("snapshot entry type should read");
            if file_type.is_dir() {
                entries.push(SnapshotEntry::Directory(path.clone()));
                Self::capture_directory(root, &path, entries);
            } else if file_type.is_symlink() {
                let target = fs::read_link(root.join(&path)).expect("read the link");
                entries.push(SnapshotEntry::Link { path, target });
            } else {
                assert!(
                    file_type.is_file(),
                    "a snapshot holds only files, links and directories: {}",
                    path.display()
                );
                let absolute = root.join(&path);
                let metadata = fs::metadata(&absolute).expect("read the snapshot metadata");
                let registration =
                    if path.starts_with(".git/worktrees") && path.ends_with("commondir") {
                        RegistrationTime::Preserve(
                            metadata.modified().expect("read the birth mark"),
                            Registration::from_metadata(&absolute, &metadata)
                                .expect("read the registration"),
                        )
                    } else {
                        RegistrationTime::OrdinaryFile
                    };
                entries.push(SnapshotEntry::File {
                    registration,
                    contents: fs::read(&absolute).expect("snapshot file should read"),
                    permissions: metadata.permissions(),
                    path,
                });
            }
        }
    }

    /// Replace text in file contents and renew the names of checkout baselines and markers.
    ///
    /// Returns the path of each file it changed, relative to the captured root.
    ///
    /// # Panics
    ///
    /// Panics when a file that contains `from` is not UTF-8 text.
    #[must_use]
    pub fn replace_text(&mut self, from: &str, to: &str) -> Vec<PathBuf> {
        let ledger = Path::new(".git").join(LEDGER_DIRECTORY_NAME);
        let main = ledger.join(MAIN);
        let linked = ledger.join(CHECKOUTS);
        let names = [
            (checkout_names::baseline(from), checkout_names::baseline(to)),
            (checkout_names::marker(from), checkout_names::marker(to)),
        ];
        let mut changed = Vec::new();
        for entry in &mut self.entries {
            let SnapshotEntry::File { path, contents, .. } = entry else {
                continue;
            };
            let replacement = names.iter().find(|(old, _)| {
                path.ends_with(old) && (path.starts_with(&main) || path.starts_with(&linked))
            });
            let replace = contents
                .windows(from.len())
                .any(|window| window == from.as_bytes());
            if let Some((_, new)) = replacement {
                path.set_file_name(new);
            } else if !replace {
                continue;
            }
            if replace {
                let replaced = str::from_utf8(contents)
                    .expect("a file that holds replaced text should be UTF-8")
                    .replace(from, to);
                *contents = replaced.into_bytes();
            }
            changed.push(path.clone());
        }
        changed
    }

    /// Restore the captured entries under `root`. Keep unchanged files in place.
    ///
    /// # Panics
    ///
    /// Panics when the current contents of `root` cannot be removed or a captured
    /// entry cannot be written.
    pub fn restore(&self, root: &Path) {
        let saved = self
            .entries
            .iter()
            .map(|entry| {
                let path = match entry {
                    SnapshotEntry::Directory(path)
                    | SnapshotEntry::Link { path, .. }
                    | SnapshotEntry::File { path, .. } => path,
                };
                (root.join(path), entry)
            })
            .collect();
        remove_changes(root, &saved).expect("remove changes since the snapshot");
        let mut registrations = Vec::new();
        for entry in &self.entries {
            match entry {
                SnapshotEntry::Link { path, target } => {
                    symlink(target, root.join(path)).expect("restore the link");
                },
                SnapshotEntry::Directory(path) => {
                    fs::create_dir_all(root.join(path)).expect("snapshot directory should restore");
                },
                SnapshotEntry::File {
                    path,
                    contents,
                    permissions,
                    registration,
                } => {
                    let absolute = root.join(path);
                    if let RegistrationTime::Preserve(_, previous) = registration {
                        registrations.push((absolute.clone(), *previous));
                    }
                    if absolute.is_file() {
                        continue;
                    }
                    if permissions.mode() & 0o111 != 0
                        && contents.starts_with(b"#!/bin/sh\n# cargo-berth managed hook:")
                    {
                        ImmutableShellExecutable::prepare(contents, permissions.clone())
                            .link(&absolute);
                    } else {
                        fs::write(&absolute, contents).expect("snapshot file should restore");
                        if let RegistrationTime::Preserve(time, _) = registration {
                            File::open(&absolute)
                                .and_then(|file| file.set_modified(*time))
                                .expect("restore the birth mark");
                        }
                        fs::set_permissions(&absolute, permissions.clone())
                            .expect("snapshot file permissions should restore");
                    }
                },
            }
        }
        restore_checkout_entries(root, registrations).expect("restore the checkout entries");
    }
}

/// Keep unchanged files. A new commondir inode would identify a different checkout.
fn remove_changes(root: &Path, saved: &HashMap<PathBuf, &SnapshotEntry>) -> std::io::Result<()> {
    for item in fs::read_dir(root)? {
        let item = item?;
        let path = item.path();
        let kind = item.file_type()?;
        match saved.get(&path) {
            Some(SnapshotEntry::Directory(_)) if kind.is_dir() => remove_changes(&path, saved)?,
            Some(SnapshotEntry::File {
                contents,
                permissions,
                registration,
                ..
            }) if kind.is_file()
                && item.metadata()?.permissions() == *permissions
                && !matches!(registration, RegistrationTime::Preserve(time, _) if item.metadata()?.modified()? != *time)
                && fs::read(&path).is_ok_and(|bytes| bytes == *contents) => {},
            _ if kind.is_dir() => fs::remove_dir_all(path)?,
            _ => fs::remove_file(path)?,
        }
    }
    Ok(())
}

/// Stage the old directories first. A restored file can reuse another registration's inode.
fn restore_checkout_entries(
    root: &Path,
    registrations: Vec<(PathBuf, Registration)>,
) -> std::io::Result<()> {
    let ledger = root.join(".git").join(LEDGER_DIRECTORY_NAME);
    let mut staged = Vec::new();
    for (path, previous) in registrations {
        let old = previous.entry(&ledger);
        if !old.is_dir() || old.is_symlink() {
            continue;
        }
        let current = Registration::linked(&path)?;
        if previous == current {
            continue;
        }
        let name = path
            .parent()
            .and_then(Path::file_name)
            .ok_or_else(|| std::io::Error::other("missing registration name"))?;
        let temporary = ledger
            .join(CHECKOUTS)
            .join(format!(".restore-{}", staged.len()));
        fs::rename(&old, &temporary)?;
        staged.push((
            temporary,
            ledger.join(checkout_names::LINKED).join(name),
            previous,
            current,
        ));
    }
    for (temporary, link, previous, current) in staged {
        let entry = current.entry(&ledger);
        fs::rename(temporary, &entry)?;
        let path = entry.join(checkout_names::IDENTITY);
        if previous.mark() != current.mark() && path.is_file() {
            let mut saved: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
            saved["mark"] = serde_json::to_value(current.mark())?;
            fs::write(path, serde_json::to_vec(&saved)?)?;
        }
        if fs::read_link(&link).is_ok_and(|target| target == previous.entry(Path::new(".."))) {
            fs::remove_file(&link)?;
            symlink(current.entry(Path::new("..")), link)?;
        }
    }
    Ok(())
}

/// An executable inode owned by the fixture cache and never rewritten by a copy.
/// Callers replacing an installed hook must unlink its private name before writing.
pub(super) struct ImmutableShellExecutable {
    source: PathBuf,
}

impl ImmutableShellExecutable {
    pub(super) fn prepare(contents: &[u8], permissions: Permissions) -> Self {
        let mut identity = DefaultHasher::new();
        contents.hash(&mut identity);
        permissions.mode().hash(&mut identity);
        let cache = fixture_cache::fixture_cache_root().join("executables");
        fs::create_dir_all(&cache).expect("executable cache should exist");
        let source = cache.join(format!("{:016x}", identity.finish()));
        let lock = File::create(source.with_extension("lock"))
            .expect("executable preparation lock should open");
        lock.lock()
            .expect("one preparer should own each executable");
        if source.exists() {
            assert_eq!(
                fs::read(&source).expect("shared executable should read"),
                contents,
                "an immutable executable was modified"
            );
        } else {
            fs::write(&source, contents).expect("shared executable should write once");
            fs::set_permissions(&source, permissions).expect("shared executable should execute");
        }
        let ready = source.with_extension("ready");
        if !ready.exists() {
            let warmed = Command::new(&source)
                .arg("preparing")
                .env("CARGO_BERTH_BYPASS", "1")
                .env("CARGO_BERTH_TEST_EXECUTABLE_WARMUP", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .bounded_status()
                .expect("shared executable should prepare");
            assert!(warmed.success(), "shared executable preparation failed");
            File::create(ready).expect("executable preparation should record");
        }
        Self { source }
    }

    pub(super) fn link(&self, destination: &Path) {
        if destination.exists() {
            fs::remove_file(destination).expect("previous executable name should unlink");
        }
        fs::hard_link(&self.source, destination)
            .or_else(|error| {
                if error.kind() == ErrorKind::CrossesDevices {
                    fs::copy(&self.source, destination).map(|_| ())
                } else {
                    Err(error)
                }
            })
            .expect("fixture should link its executable or copy it across filesystems");
    }
}
