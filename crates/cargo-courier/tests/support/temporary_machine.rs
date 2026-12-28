//! A machine whose folders exist only as long as the test uses them.

use std::io;
use std::ops::Deref;
use std::path::Path;

use tempfile::Builder;
use tempfile::TempDir;

use super::folder;
use super::machine::Folders;
use super::machine::Machine;

/// A `Machine` with its two folders. The drop removes them.
pub(crate) struct TemporaryMachine {
    machine:  Machine,
    _root:    TempDir,
    _runtime: TempDir,
}

impl TemporaryMachine {
    /// The machine with the alias `alias`, which runs the executable `program`.
    pub(crate) fn new(alias: &str, program: &str) -> io::Result<Self> {
        Self::with_root(alias, program, folder::temporary()?)
    }

    pub(crate) fn with_root(alias: &str, program: &str, root: TempDir) -> io::Result<Self> {
        // The path of a socket must be short.
        let runtime = Builder::new().tempdir_in("/tmp")?;
        let folders = Folders {
            root:    root.path().to_owned(),
            runtime: runtime.path().to_owned(),
        };
        Ok(Self {
            machine:  Machine::new(alias, Path::new(program), folders)?,
            _root:    root,
            _runtime: runtime,
        })
    }
}

impl Deref for TemporaryMachine {
    type Target = Machine;

    fn deref(&self) -> &Self::Target { &self.machine }
}
