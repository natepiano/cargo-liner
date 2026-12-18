//! Read inputs outside Git and the ledger. A follow memo cannot reuse these reads.

use std::ffi::OsString;
use std::fs;
use std::fs::FileType;
use std::io;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::process::Stdio;

use crate::tip_reads;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Links {
    Follow,
    NoFollow,
}

/// Which result of a program the caller reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Capture {
    StatusAndOutput,
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgramKind {
    Git,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathKind {
    File,
    Folder,
    Link,
    Other,
    Absent,
}

/// One entry of a folder, in the order that the system lists it.
pub(crate) struct FolderEntry {
    pub(crate) name: OsString,
    pub(crate) path: PathBuf,
    pub(crate) kind: PathKind,
}

/// The size and modification time of a file.
pub(crate) struct FileIdentity {
    pub(crate) size:              u64,
    pub(crate) modified:          i64,
    pub(crate) modified_fraction: i64,
}

pub(crate) fn read(path: &Path) -> io::Result<Vec<u8>> {
    tip_reads::outside();
    fs::read(path)
}

pub(crate) fn read_to_string(path: &Path) -> io::Result<String> {
    String::from_utf8(read(path)?).map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
}

pub(crate) fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    tip_reads::outside();
    fs::canonicalize(path)
}

pub(crate) fn var_os(name: &str) -> Option<OsString> {
    tip_reads::outside();
    std::env::var_os(name)
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    tip_reads::outside();
    std::env::home_dir()
}

pub(crate) fn read_dir(path: &Path) -> io::Result<Vec<FolderEntry>> {
    tip_reads::outside();
    fs::read_dir(path)?
        .map(|entry| {
            let entry = entry?;
            let kind = entry.file_type().map_or(PathKind::Other, file_kind);
            Ok(FolderEntry {
                name: entry.file_name(),
                path: entry.path(),
                kind,
            })
        })
        .collect()
}

pub(crate) fn is_file(path: &Path) -> bool { path_kind(path, Links::Follow) == PathKind::File }

pub(crate) fn is_dir(path: &Path) -> bool { path_kind(path, Links::Follow) == PathKind::Folder }

pub(crate) fn path_kind(path: &Path, links: Links) -> PathKind {
    tip_reads::outside();
    let metadata = match links {
        Links::Follow => fs::metadata(path),
        Links::NoFollow => fs::symlink_metadata(path),
    };
    metadata.map_or(PathKind::Absent, |metadata| file_kind(metadata.file_type()))
}

fn file_kind(kind: FileType) -> PathKind {
    if kind.is_file() {
        PathKind::File
    } else if kind.is_dir() {
        PathKind::Folder
    } else if kind.is_symlink() {
        PathKind::Link
    } else {
        PathKind::Other
    }
}

pub(crate) fn executable_file(path: &Path) -> bool {
    tip_reads::outside();
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

pub(crate) fn identity(path: &Path) -> io::Result<FileIdentity> {
    tip_reads::outside();
    let metadata = fs::metadata(path)?;
    Ok(FileIdentity {
        size:              metadata.len(),
        modified:          metadata.mtime(),
        modified_fraction: metadata.mtime_nsec(),
    })
}

/// Run a program that reads no standard input and writes nothing that the caller reads.
pub(crate) fn status(command: &mut Command) -> io::Result<ExitStatus> {
    run(
        command,
        Capture::Status,
        ProgramKind::Other,
        Command::output,
    )
    .map(|output| output.status)
}

/// Mark the command as an outside input and configure its standard streams.
pub(crate) fn run(
    command: &mut Command,
    capture: Capture,
    _kind: ProgramKind,
    execute: impl FnOnce(&mut Command) -> io::Result<Output>,
) -> io::Result<Output> {
    let _ = command.stdin(Stdio::null());
    if capture == Capture::Status {
        let _ = command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    tip_reads::outside();
    execute(command)
}
