//! What a file or a folder uses on the disk.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;

use serde::Serialize;

use crate::mailbox::durable;

/// The files below one path, and what they use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct DiskUse {
    pub(super) files:              u64,
    /// The sum of the lengths of the files.
    pub(super) length_bytes:       u64,
    pub(super) largest_file_bytes: u64,
    /// The bytes that the files and the folders use on the disk.
    pub(super) allocated_bytes:    u64,
}

impl DiskUse {
    /// The use of `path` and of all files below it. An absent path uses nothing.
    pub(super) fn of(path: &Path) -> io::Result<Self> {
        let metadata = match path.symlink_metadata() {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            metadata => metadata?,
        };
        let allocated_bytes = durable::blocks(&metadata);
        if !metadata.is_dir() {
            return Ok(Self {
                files: 1,
                length_bytes: metadata.len(),
                largest_file_bytes: metadata.len(),
                allocated_bytes,
            });
        }
        let folder = Self {
            allocated_bytes,
            ..Self::default()
        };
        fs::read_dir(path)?.try_fold(folder, |sum, entry| Ok(sum.plus(Self::of(&entry?.path())?)))
    }

    /// The use of both together.
    fn plus(self, other: Self) -> Self {
        Self {
            files:              self.files + other.files,
            length_bytes:       self.length_bytes + other.length_bytes,
            largest_file_bytes: self.largest_file_bytes.max(other.largest_file_bytes),
            allocated_bytes:    self.allocated_bytes + other.allocated_bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;

    use tempfile::TempDir;

    use super::DiskUse;

    #[test]
    fn a_folder_has_the_files_of_its_folders() -> io::Result<()> {
        let folder = TempDir::new()?;
        let below = folder.path().join("below");
        assert_eq!(DiskUse::of(&below)?, DiskUse::default());

        fs::create_dir(&below)?;
        let empty = DiskUse::of(folder.path())?;
        fs::write(folder.path().join("one"), "123")?;
        fs::write(below.join("two"), "12345")?;
        let used = DiskUse::of(folder.path())?;
        assert_eq!(
            (used.files, used.length_bytes, used.largest_file_bytes),
            (2, 8, 5)
        );
        assert!(used.allocated_bytes >= empty.allocated_bytes, "{used:?}");
        Ok(())
    }
}
