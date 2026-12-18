use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

#[derive(Clone, Eq, PartialEq)]
struct SourceRevision {
    modified: SystemTime,
    length:   u64,
    #[cfg(unix)]
    identity: FileIdentity,
}

#[cfg(unix)]
#[derive(Clone, Eq, PartialEq)]
struct FileIdentity {
    device:              u64,
    inode:               u64,
    changed_seconds:     i64,
    changed_nanoseconds: i64,
}

impl SourceRevision {
    fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            modified:              metadata.modified()?,
            length:                metadata.len(),
            #[cfg(unix)]
            identity:              {
                FileIdentity {
                    device:              metadata.dev(),
                    inode:               metadata.ino(),
                    changed_seconds:     metadata.ctime(),
                    changed_nanoseconds: metadata.ctime_nsec(),
                }
            },
        })
    }
}

struct MeasuredSource<T> {
    revision: SourceRevision,
    counts:   T,
}

/// Cache measurements by file path and revision.
pub struct SourceFileMeasurements<T> {
    files:      HashMap<PathBuf, MeasuredSource<T>>,
    /// Number of calls to the measurement function.
    pub reads:  usize,
    /// Number of measurements that the cache supplied.
    pub reuses: usize,
}

impl<T> SourceFileMeasurements<T> {
    /// Return the number of cached files.
    #[must_use]
    pub fn files_len(&self) -> usize { self.files.len() }
}

impl<T: Clone> SourceFileMeasurements<T> {
    /// Return a cached measurement or read the file if its revision changed.
    ///
    /// # Errors
    /// Return the error if the initial metadata check or the read fails.
    pub fn measure(&mut self, path: &Path, read: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let revision = SourceRevision::read(path)?;
        if let Some(measured) = self.files.get(path)
            && measured.revision == revision
        {
            self.reuses += 1;
            return Ok(measured.counts.clone());
        }
        self.reads += 1;
        let counts = read()?;
        // A concurrent save must not attach older counts to the newer revision.
        if SourceRevision::read(path).is_ok_and(|after| after == revision) {
            self.files.insert(
                path.to_path_buf(),
                MeasuredSource {
                    revision,
                    counts: counts.clone(),
                },
            );
        } else {
            self.files.remove(path);
        }
        Ok(counts)
    }

    /// Remove measurements for files absent from the latest scan.
    pub fn retain_seen(&mut self, paths: &HashSet<PathBuf>) {
        self.files.retain(|path, _| paths.contains(path));
    }
}

impl<T> Default for SourceFileMeasurements<T> {
    fn default() -> Self {
        Self {
            files:  HashMap::new(),
            reads:  0,
            reuses: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_files_reuse_counts_and_only_edits_are_read() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let a = directory.path().join("a.rs");
        let b = directory.path().join("b.rs");
        fs::write(&a, "a")?;
        fs::write(&b, "b")?;
        let mut measurements = SourceFileMeasurements::default();
        for _ in 0..128 {
            for path in [&a, &b] {
                measurements.measure(path, || fs::read_to_string(path))?;
            }
        }
        assert_eq!(measurements.reads, 2);
        assert_eq!(measurements.reuses, 254);
        fs::write(&a, "edited source")?;
        assert_eq!(
            measurements.measure(&a, || fs::read_to_string(&a))?,
            "edited source"
        );
        measurements.measure(&b, || fs::read_to_string(&b))?;
        assert_eq!(measurements.reads, 3);
        assert_eq!(measurements.files.len(), 2);
        Ok(())
    }

    #[test]
    fn removed_files_do_not_accumulate() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut measurements = SourceFileMeasurements::default();
        for index in 0..128 {
            let path = directory.path().join(format!("{index}.rs"));
            fs::write(&path, "source")?;
            measurements.measure(&path, || fs::read_to_string(&path))?;
            measurements.retain_seen(&HashSet::from([path.clone()]));
            assert_eq!(measurements.files.len(), 1);
            fs::remove_file(path)?;
        }
        Ok(())
    }
}
