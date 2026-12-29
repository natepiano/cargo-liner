use std::fs;
use std::io;
use std::path::PathBuf;

use super::entries;
use super::machine::Machine;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StateEntry {
    Folder(PathBuf),
    File(Vec<u8>, PathBuf),
}

impl Machine {
    pub(crate) fn snapshot(&self) -> io::Result<Vec<StateEntry>> {
        let mut pending = vec![self.0.path().join("state")];
        let mut state = Vec::new();
        while let Some(path) = pending.pop() {
            let entry = if path.is_dir() {
                pending.extend(entries(&path)?);
                StateEntry::Folder(path)
            } else {
                StateEntry::File(fs::read(&path)?, path)
            };
            state.push(entry);
        }
        Ok(state)
    }
}
