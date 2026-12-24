//! Whether an open file is still at its path.

use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::io::Result as IoResult;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Whether `file`, which can be a folder, is still the file at `path`. Another process can remove
/// it between the open and the lock, and a new file can then be at the path.
pub(crate) fn is_at(file: &File, path: &Path) -> IoResult<bool> {
    let open = file.metadata()?;
    match fs::metadata(path) {
        Ok(current) => Ok((current.dev(), current.ino()) == (open.dev(), open.ino())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::fs::File;

    use tempfile::TempDir;

    use super::is_at;

    #[test]
    fn a_folder_that_was_replaced_is_not_at_its_path() {
        let parent = TempDir::new().unwrap();
        let path = parent.path().join("folder");
        fs::create_dir(&path).unwrap();
        let folder = File::open(&path).unwrap();
        assert!(is_at(&folder, &path).unwrap());
        fs::remove_dir(&path).unwrap();
        assert!(!is_at(&folder, &path).unwrap());
        fs::create_dir(&path).unwrap();
        assert!(!is_at(&folder, &path).unwrap());
    }
}
