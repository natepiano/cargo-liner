//! Atomic publication of a file and its directory entry.

use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Result as IoResult;
use std::io::Write;
use std::path::Path;

use serde::Serialize;
use uuid::Uuid;

use super::FileOperationError;

fn write_temporary_file(
    file: &mut impl Write,
    temporary_path: &Path,
    bytes: &[u8],
) -> Result<(), FileOperationError> {
    file.write_all(bytes).map_err(FileOperationError::at(
        "write the temporary file",
        temporary_path,
    ))
}

pub(crate) fn replace(
    directory: &Path,
    path: &Path,
    temporary_path: &Path,
    bytes: &[u8],
) -> Result<(), FileOperationError> {
    StagedFile::write(path, temporary_path, bytes)?.commit(directory)
}

pub(super) enum FileCreation {
    Created,
    Occupied,
}

/// Discard a temporary file if its writer cancels publication or encounters an error.
pub(super) struct StagedFile<'a> {
    path:      &'a Path,
    temporary: &'a Path,
    renamed:   bool,
}

impl<'a> StagedFile<'a> {
    pub(super) fn write(
        path: &'a Path,
        temporary: &'a Path,
        bytes: &[u8],
    ) -> Result<Self, FileOperationError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temporary)
            .map_err(FileOperationError::at(
                "create the temporary file",
                temporary,
            ))?;
        let staged = Self {
            path,
            temporary,
            renamed: false,
        };
        write_temporary_file(&mut file, temporary, bytes)?;
        sync_file(&file, path, temporary)?;
        Ok(staged)
    }

    /// Attach a complete file only if another writer has not already filled the gap.
    pub(super) fn create(self, directory: &Path) -> Result<FileCreation, FileOperationError> {
        match fs::hard_link(self.temporary, self.path) {
            Ok(()) => {},
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                return Ok(FileCreation::Occupied);
            },
            Err(error) => return Err(FileOperationError::new("create the file", self.path, error)),
        }
        let path = self.path;
        drop(self);
        sync_directory(directory, path)?;
        Ok(FileCreation::Created)
    }

    pub(super) fn commit(mut self, directory: &Path) -> Result<(), FileOperationError> {
        fs::rename(self.temporary, self.path)
            .map_err(FileOperationError::at("replace the file", self.path))?;
        self.renamed = true;
        sync_directory(directory, self.path)
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if !self.renamed {
            drop(fs::remove_file(self.temporary));
        }
    }
}

/// Finish a previous publication without replacing its matching record.
pub(super) fn sync_existing(directory: &Path, path: &Path) -> Result<(), FileOperationError> {
    let file = File::open(path).map_err(FileOperationError::at("open the existing file", path))?;
    sync_file(&file, path, path)?;
    sync_directory(directory, path)
}

fn sync_file(file: &File, destination: &Path, path: &Path) -> Result<(), FileOperationError> {
    let operation = if destination == path {
        "sync the existing file"
    } else {
        "sync the temporary file"
    };
    #[cfg(test)]
    sync_tests::observe(destination, sync_tests::SyncStep::File)
        .map_err(FileOperationError::at(operation, path))?;
    file.sync_all()
        .map_err(FileOperationError::at(operation, path))
}

pub(super) fn sync_parent(directory: &Path) -> IoResult<()> {
    #[cfg(test)]
    sync_tests::observe(directory, sync_tests::SyncStep::Directory)?;
    File::open(directory)?.sync_all()
}

fn sync_directory(directory: &Path, path: &Path) -> Result<(), FileOperationError> {
    let directory_error = |operation: &'static str| {
        move |source| {
            FileOperationError::new(
                format!("{operation} the directory for {}", path.display()),
                directory,
                source,
            )
        }
    };
    let parent = File::open(directory).map_err(directory_error("open"))?;
    sync_open_directory(&parent, path).map_err(directory_error("sync"))
}

pub(super) fn sync_open_directory(folder: &File, path: &Path) -> IoResult<()> {
    #[cfg(test)]
    sync_tests::observe(path, sync_tests::SyncStep::Directory)?;
    #[cfg(not(test))]
    let _ = path;
    folder.sync_all()
}

/// Replace one disposable record through a temporary file, so a reader never sees half of one.
///
/// No writer waits for a lock or for the disk, and a failure keeps the earlier record.
pub(crate) fn publish_record(record_path: &Path, record: &impl Serialize) {
    if let Ok(bytes) = serde_json::to_vec(record) {
        publish_bytes(record_path, &bytes);
    }
}

/// Replace a disposable record atomically without a file lock or disk sync.
pub(crate) fn publish_bytes(record_path: &Path, bytes: &[u8]) {
    let Some(file_name) = record_path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let temporary_path = record_path.with_file_name(format!("{file_name}.{}.tmp", Uuid::now_v7()));
    publish_bytes_via(record_path, &temporary_path, bytes);
}

/// Write the bytes to a new temporary path before replacing the record.
pub(crate) fn publish_bytes_via(record_path: &Path, temporary_path: &Path, bytes: &[u8]) {
    if fs::write(temporary_path, bytes)
        .and_then(|()| fs::rename(temporary_path, record_path))
        .is_err()
    {
        std::mem::drop(fs::remove_file(temporary_path));
    }
}

#[cfg(test)]
pub(crate) mod sync_tests {
    use std::cell::RefCell;
    use std::fs::File;
    use std::fs::TryLockError;
    use std::io;
    use std::path::Path;
    use std::path::PathBuf;

    use crate::ids::CoordinationRunId;
    use crate::ledger::CheckoutEntry;
    use crate::ledger::WorktreeContext;
    use crate::ledger::checkout_names::COORDINATION_RUN_MARKER_ENTRY_PREFIX;
    use crate::ledger::constants::LOCK_FILE_NAME;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum SyncStep {
        File,
        Directory,
    }

    #[derive(Clone, Copy, Eq, PartialEq)]
    pub(crate) enum MarkerSync {
        Succeed,
        Fail,
    }

    enum SyncTarget {
        Directory {
            path:    PathBuf,
            fail_at: Option<SyncStep>,
        },
        Marker {
            path:    PathBuf,
            lock:    File,
            outcome: MarkerSync,
        },
        ConcurrentMarker {
            path: PathBuf,
            run:  CoordinationRunId,
        },
    }

    struct SyncProbe {
        target: SyncTarget,
        steps:  Vec<SyncStep>,
    }

    thread_local! {
        static PROBE: RefCell<Option<SyncProbe>> = const { RefCell::new(None) };
    }

    struct RestoreProbe(Option<SyncProbe>);

    impl Drop for RestoreProbe {
        fn drop(&mut self) { PROBE.replace(self.0.take()); }
    }

    pub(crate) fn record<Output>(
        directory: &Path,
        fail_at: Option<SyncStep>,
        action: impl FnOnce() -> Output,
    ) -> (Output, Vec<SyncStep>) {
        observe_syncs(
            SyncTarget::Directory {
                path: directory.to_path_buf(),
                fail_at,
            },
            action,
        )
    }

    fn observe_syncs<T>(target: SyncTarget, action: impl FnOnce() -> T) -> (T, Vec<SyncStep>) {
        let _restore = RestoreProbe(PROBE.replace(Some(SyncProbe {
            target,
            steps: Vec::new(),
        })));
        let output = action();
        let steps = PROBE.take().map_or_default(|probe| probe.steps);
        (output, steps)
    }

    pub(crate) fn replace_marker_during_sync<T>(
        path: PathBuf,
        run: CoordinationRunId,
        action: impl FnOnce() -> T,
    ) -> T {
        let (output, steps) = observe_syncs(SyncTarget::ConcurrentMarker { path, run }, action);
        assert_eq!(steps, [SyncStep::File]);
        output
    }

    /// A separate descriptor must fail to take the lock during the marker file sync.
    pub(crate) fn require_locked_marker<T>(
        context: &WorktreeContext,
        outcome: MarkerSync,
        action: impl FnOnce() -> T,
    ) -> io::Result<T> {
        let lock = File::options()
            .read(true)
            .write(true)
            .open(context.ledger_directory().join(LOCK_FILE_NAME))?;
        let path = CheckoutEntry::for_context(context)
            .map_err(io::Error::other)?
            .directory()
            .to_owned();
        let (output, steps) = observe_syncs(
            SyncTarget::Marker {
                path,
                lock,
                outcome,
            },
            action,
        );
        match outcome {
            MarkerSync::Succeed => assert_eq!(steps, [SyncStep::File, SyncStep::Directory]),
            MarkerSync::Fail => assert_eq!(steps, [SyncStep::File]),
        }
        Ok(output)
    }

    pub(super) fn observe(path: &Path, step: SyncStep) -> io::Result<()> {
        PROBE.with_borrow_mut(|probe| {
            let Some(probe) = probe else {
                return Ok(());
            };
            match &probe.target {
                SyncTarget::Directory {
                    path: directory,
                    fail_at,
                } if path.parent() == Some(directory.as_path()) => {
                    probe.steps.push(step);
                    if *fail_at == Some(step) {
                        return Err(io::Error::other(format!("injected {step:?} sync failure")));
                    }
                },
                SyncTarget::Marker {
                    path: marker,
                    lock,
                    outcome,
                } if path.parent() == Some(marker.as_path())
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            name.starts_with(COORDINATION_RUN_MARKER_ENTRY_PREFIX)
                        }) =>
                {
                    probe.steps.push(step);
                    assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
                    if *outcome == MarkerSync::Fail {
                        return Err(io::Error::other("injected marker sync failure"));
                    }
                },
                SyncTarget::ConcurrentMarker { path: marker, run }
                    if path == marker && step == SyncStep::File =>
                {
                    probe.steps.push(step);
                    std::fs::write(marker, run.to_string())?;
                },
                _ => {},
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::sync_tests;
    use super::sync_tests::SyncStep;

    #[test]
    fn temporary_write_failure_names_the_temporary_file() -> Result<(), Box<dyn std::error::Error>>
    {
        let path = std::path::Path::new("/repo/marker.tmp");
        let mut full: &mut [u8] = &mut [];
        let error = super::write_temporary_file(&mut full, path, b"marker")
            .err()
            .ok_or("expected short write")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot write the temporary file at /repo/marker.tmp: {}",
                error.cause()
            )
        );
        Ok(())
    }

    #[test]
    fn publication_reports_the_failed_step() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let directory = root.path();
        let path = directory.join("marker");
        let temp = directory.join("marker.tmp");
        for (step, operation, file) in [
            (
                SyncStep::File,
                "sync the temporary file".to_owned(),
                temp.as_path(),
            ),
            (
                SyncStep::Directory,
                format!("sync the directory for {}", path.display()),
                directory,
            ),
        ] {
            let (result, _) = sync_tests::record(directory, Some(step), || {
                super::replace(directory, &path, &temp, b"marker")
            });
            let error = result.err().ok_or("expected sync failure")?;
            assert_eq!(
                error.to_string(),
                format!(
                    "Cannot {operation} at {}: injected {step:?} sync failure",
                    file.display()
                )
            );
        }
        let missing = directory.join("missing");
        let error = super::replace(&missing, &path, &temp, b"marker")
            .err()
            .ok_or("expected missing directory")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot open the directory for {} at {}: {}",
                path.display(),
                missing.display(),
                error.cause()
            )
        );
        for (destination, temporary, operation) in [
            (path.as_path(), directory, "create the temporary file"),
            (directory, temp.as_path(), "replace the file"),
        ] {
            let error = super::replace(directory, destination, temporary, b"marker")
                .err()
                .ok_or("expected publication failure")?;
            assert_eq!(
                error.to_string(),
                format!(
                    "Cannot {operation} at {}: {}",
                    directory.display(),
                    error.cause()
                )
            );
        }
        Ok(())
    }
}
