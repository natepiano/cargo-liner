//! The open of a file that must be a regular one.

use std::fs::File;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result as IoResult;
use std::path::Path;

use rustix::fs;
use rustix::fs::Mode;
use rustix::fs::OFlags;

use crate::outcome;

/// Opens the file at `path` to read it. A path that is not a regular file is an error at once. The
/// usual open of a named pipe waits until a program writes to it.
pub(crate) fn open(path: &Path) -> IoResult<File> { outcome::at("open", path, open_regular(path)) }

fn open_regular(path: &Path) -> IoResult<File> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(fs::open(path, flags, Mode::empty())?);
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(Error::new(
            ErrorKind::InvalidInput,
            "the path is not a regular file",
        ))
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::io;
    use std::io::ErrorKind;
    use std::process::Command;

    use tempfile::TempDir;

    use super::open;

    #[test]
    fn only_a_regular_file_opens() {
        let folder = TempDir::new().unwrap();
        let file = folder.path().join("file");
        fs::write(&file, "text").unwrap();
        assert_eq!(io::read_to_string(open(&file).unwrap()).unwrap(), "text");
        assert_eq!(
            open(&folder.path().join("absent")).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            open(folder.path()).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        // No program writes to this pipe.
        let pipe = folder.path().join("pipe");
        assert!(
            Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(open(&pipe).unwrap_err().kind(), ErrorKind::InvalidInput);
    }
}
