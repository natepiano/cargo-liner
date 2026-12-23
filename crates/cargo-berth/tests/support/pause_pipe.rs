//! A pipe that pauses a program of a test and ends that program with the test.

use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;

use cargo_berth_test_support::FixtureCommand;

/// A FIFO that a paused program reads.
///
/// The test process holds the FIFO open. A program that waits gets the end of the file when the
/// test drops this value or stops, also when the program is in a process group of its own.
pub(super) struct PausePipe {
    path: PathBuf,
    file: File,
}

impl PausePipe {
    /// Create the FIFO at `path` and hold it open.
    pub(super) fn create(path: PathBuf) -> io::Result<Self> {
        let created = FixtureCommand::new("mkfifo").arg(&path).output()?;
        if !created.status.success() {
            return Err(io::Error::other(format!("create a FIFO: {created:?}")));
        }
        // An open for reading and writing does not wait for the other end.
        let file = OpenOptions::new().read(true).write(true).open(&path)?;
        Ok(Self { path, file })
    }

    pub(super) fn path(&self) -> &Path { &self.path }

    /// Write one line for the paused program. Keep this value until the program ends.
    pub(super) fn resume(&mut self) -> io::Result<()> { self.file.write_all(b"continue\n") }
}

impl Drop for PausePipe {
    fn drop(&mut self) {
        // The path goes before the file closes. A program that did not open the FIFO yet then fails
        // at once.
        let _ = fs::remove_file(&self.path);
    }
}
