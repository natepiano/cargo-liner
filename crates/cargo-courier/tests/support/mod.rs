//! Mailbox checks for the executable.

pub(crate) mod machine;
mod snapshot;
use std::fs;
use std::io;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use machine::Machine;

impl Machine {
    pub(crate) fn send(&self, address: &str, body: &str) -> std::process::Command {
        self.command(&["send", "--to", address, "--text", body])
    }

    pub(crate) fn state(&self) -> PathBuf { self.0.path().join("state/cargo-courier") }

    pub(crate) fn mailbox(&self, id: &str) -> PathBuf { self.state().join("mailboxes").join(id) }
}

pub(crate) fn entries(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(folder)?
        .map(|entry| entry.map(|item| item.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort_unstable();
    Ok(paths)
}

pub(crate) fn saved(output: &std::process::Output) -> io::Result<String> {
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(text.lines().count(), 1, "{text}");
    let (id, _) = text
        .strip_prefix("SAVED: ")
        .and_then(|line| line.split_once(" for "))
        .ok_or_else(|| io::Error::other(text.to_string()))?;
    uuid::Uuid::parse_str(id).map_err(io::Error::other)?;
    Ok(id.to_owned())
}

pub(crate) fn body_pipe(body: &[u8]) -> io::Result<io::PipeReader> {
    let (input, mut writer) = io::pipe()?;
    writer.write_all(body)?;
    Ok(input)
}
