//! Read inputs that live outside Git and the ledger, and record each read while a request
//! records them. A stored `next` answer keeps the record, and a later request reads each input
//! again to prove that the answer still holds.

use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::fs::FileType;
use std::io;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;

use rayon::prelude::*;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest as _;
use sha2::Sha256;

use crate::facts;
use crate::next::DecisionStaff;
use crate::tip_reads;

/// One input read outside Git and the ledger, with what the read gave.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "read", rename_all = "snake_case")]
pub(crate) enum OutsideRead {
    /// The bytes of a file.
    File {
        path:    String,
        content: ReadResult,
    },
    /// The staff fields that proposal selection reads.
    DecisionStaff {
        path:       String,
        projection: String,
    },
    /// The names and kinds of the entries of a folder.
    Folder {
        path:    String,
        entries: ReadResult,
    },
    /// The kind of a path.
    Kind {
        path:  String,
        links: Links,
        kind:  PathKind,
    },
    /// Whether a path is a file that its owner, group or others can run.
    Executable {
        path:       String,
        executable: bool,
    },
    /// The size and modification time of a file, which identify a program.
    Identity {
        path:     String,
        identity: ReadResult,
    },
    /// The canonical form of a path.
    Canonical {
        path:      String,
        canonical: ReadResult,
    },
    /// The value of an environment variable.
    Variable { name: String, value: ReadResult },
    /// The exit status, and the standard output when the caller reads it, of a program that
    /// reads no standard input.
    Program {
        program:   String,
        arguments: Vec<String>,
        directory: Option<String>,
        capture:   Capture,
        output:    ReadResult,
    },
}

/// What one read gave: a digest of its bytes, or the kind of its failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReadResult {
    Read(String),
    Absent,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Links {
    Follow,
    NoFollow,
}

/// Which result of a program the caller reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Capture {
    StatusAndOutput,
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// The reads of one request.
pub(crate) enum RecordedReads {
    /// Every outside read, in order. A later request that reads each of them again with equal
    /// results reads the same inputs.
    Checkable(Vec<OutsideRead>),
    /// The request read an input that no record can check again, such as a worktree.
    Unrecordable,
}

/// Whether each recorded read gives the same result now.
pub(crate) enum ReadCheck {
    Unchanged,
    Changed,
}

enum Recording {
    Off,
    On(Vec<OutsideRead>),
    Unrecordable,
}

static RECORDING: Mutex<Recording> = Mutex::new(Recording::Off);

/// Start to record the outside reads of this process.
pub(crate) fn start() { *recording() = Recording::On(Vec::new()); }

/// Stop recording and return the reads since `start`.
pub(crate) fn finish() -> RecordedReads {
    let recorded = std::mem::replace(&mut *recording(), Recording::Off);
    match recorded {
        Recording::On(reads) => RecordedReads::Checkable(reads),
        Recording::Off | Recording::Unrecordable => RecordedReads::Unrecordable,
    }
}

/// Mark the current record as one that no later request can check.
pub(crate) fn unrecordable() {
    tip_reads::outside();
    let mut recording = recording();
    if matches!(*recording, Recording::On(_)) {
        *recording = Recording::Unrecordable;
    }
}

/// Read each recorded input again, and stop at the first one that gives a different result.
/// The reads run in parallel: the program reads wait on child processes.
pub(crate) fn check(reads: &[OutsideRead]) -> ReadCheck {
    if reads
        .par_iter()
        .all(|read| read.again().as_ref() == Some(read))
    {
        ReadCheck::Unchanged
    } else {
        ReadCheck::Changed
    }
}

pub(crate) fn read(path: &Path) -> io::Result<Vec<u8>> {
    let result = fs::read(path);
    record(|| {
        Some(OutsideRead::File {
            path:    text(path)?,
            content: read_result(result.as_deref().map_err(io::Error::kind)),
        })
    });
    result
}

pub(crate) fn read_to_string(path: &Path) -> io::Result<String> {
    String::from_utf8(read(path)?).map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
}

pub(crate) fn record_decision_staff(path: &Path, staff: &DecisionStaff) {
    record(|| {
        Some(OutsideRead::DecisionStaff {
            path:       text(path)?,
            projection: decision_staff_digest(staff)?,
        })
    });
}

pub(crate) fn read_dir(path: &Path) -> io::Result<Vec<FolderEntry>> {
    let entries = list_folder(path);
    record(|| {
        Some(OutsideRead::Folder {
            path:    text(path)?,
            entries: folder_result(entries.as_deref().map_err(io::Error::kind)),
        })
    });
    entries
}

pub(crate) fn path_kind(path: &Path, links: Links) -> PathKind {
    let kind = read_kind(path, links);
    record(|| {
        Some(OutsideRead::Kind {
            path: text(path)?,
            links,
            kind,
        })
    });
    kind
}

pub(crate) fn is_file(path: &Path) -> bool { path_kind(path, Links::Follow) == PathKind::File }

pub(crate) fn is_dir(path: &Path) -> bool { path_kind(path, Links::Follow) == PathKind::Folder }

/// Whether `path` is a file that its owner, group or others can run.
pub(crate) fn executable_file(path: &Path) -> bool {
    let executable = read_executable(path);
    record(|| {
        Some(OutsideRead::Executable {
            path: text(path)?,
            executable,
        })
    });
    executable
}

pub(crate) fn identity(path: &Path) -> io::Result<FileIdentity> {
    let identity = read_identity(path);
    record(|| {
        Some(OutsideRead::Identity {
            path:     text(path)?,
            identity: identity_result(identity.as_ref().map_err(io::Error::kind)),
        })
    });
    identity
}

pub(crate) fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    let canonical = fs::canonicalize(path);
    record(|| {
        Some(OutsideRead::Canonical {
            path:      text(path)?,
            canonical: read_result(
                canonical
                    .as_ref()
                    .map(|path| path.as_os_str().as_encoded_bytes())
                    .map_err(io::Error::kind),
            ),
        })
    });
    canonical
}

pub(crate) fn var_os(name: &str) -> Option<OsString> {
    let value = std::env::var_os(name);
    record(|| {
        Some(OutsideRead::Variable {
            name:  name.to_owned(),
            value: variable_result(value.as_deref()),
        })
    });
    value
}

/// The home folder, which `HOME` sets.
pub(crate) fn home_dir() -> Option<PathBuf> {
    let _ = var_os("HOME");
    std::env::home_dir()
}

/// Run a program that reads no standard input, and record its status and standard output. A
/// program with explicit environment changes cannot be run again from the record.
pub(crate) fn output(command: &mut Command) -> io::Result<Output> {
    run(command, Capture::StatusAndOutput)
}

/// Run a program that reads no standard input and writes nothing that the caller reads.
pub(crate) fn status(command: &mut Command) -> io::Result<ExitStatus> {
    let _ = command.stdout(Stdio::null()).stderr(Stdio::null());
    run(command, Capture::Status).map(|output| output.status)
}

fn run(command: &mut Command, capture: Capture) -> io::Result<Output> {
    let output = command.stdin(Stdio::null()).output();
    if command.get_envs().next().is_some() {
        unrecordable();
        return output;
    }
    record(|| {
        Some(OutsideRead::Program {
            program: text(Path::new(command.get_program()))?,
            arguments: command
                .get_args()
                .map(|argument| text(Path::new(argument)))
                .collect::<Option<_>>()?,
            directory: match command.get_current_dir() {
                Some(directory) => Some(text(directory)?),
                None => None,
            },
            capture,
            output: program_result(output.as_ref().map_err(io::Error::kind), capture),
        })
    });
    output
}

impl OutsideRead {
    /// The same read, made now.
    fn again(&self) -> Option<Self> {
        Some(match self {
            Self::File { path, .. } => Self::File {
                path:    path.clone(),
                content: read_result(fs::read(path).as_deref().map_err(io::Error::kind)),
            },
            Self::DecisionStaff { path, .. } => {
                let staff = DecisionStaff::read_local(Path::new(path)).ok()?;
                Self::DecisionStaff {
                    path:       path.clone(),
                    projection: decision_staff_digest(&staff)?,
                }
            },
            Self::Folder { path, .. } => Self::Folder {
                path:    path.clone(),
                entries: folder_result(
                    list_folder(Path::new(path))
                        .as_deref()
                        .map_err(io::Error::kind),
                ),
            },
            Self::Kind { path, links, .. } => Self::Kind {
                path:  path.clone(),
                links: *links,
                kind:  read_kind(Path::new(path), *links),
            },
            Self::Executable { path, .. } => Self::Executable {
                path:       path.clone(),
                executable: read_executable(Path::new(path)),
            },
            Self::Identity { path, .. } => Self::Identity {
                path:     path.clone(),
                identity: identity_result(
                    read_identity(Path::new(path))
                        .as_ref()
                        .map_err(io::Error::kind),
                ),
            },
            Self::Canonical { path, .. } => Self::Canonical {
                path:      path.clone(),
                canonical: read_result(
                    fs::canonicalize(path)
                        .as_ref()
                        .map(|path| path.as_os_str().as_encoded_bytes())
                        .map_err(io::Error::kind),
                ),
            },
            Self::Variable { name, .. } => Self::Variable {
                name:  name.clone(),
                value: variable_result(std::env::var_os(name).as_deref()),
            },
            Self::Program {
                program,
                arguments,
                directory,
                capture,
                ..
            } => {
                let mut command = Command::new(program);
                let _ = command
                    .args(arguments)
                    .stdin(Stdio::null())
                    .stderr(Stdio::null());
                if *capture == Capture::Status {
                    let _ = command.stdout(Stdio::null());
                }
                if let Some(directory) = directory {
                    let _ = command.current_dir(directory);
                }
                Self::Program {
                    program:   program.clone(),
                    arguments: arguments.clone(),
                    directory: directory.clone(),
                    capture:   *capture,
                    output:    program_result(
                        command.output().as_ref().map_err(io::Error::kind),
                        *capture,
                    ),
                }
            },
        })
    }
}

fn recording() -> MutexGuard<'static, Recording> {
    RECORDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Add one read to the record. A read that `build` cannot express, such as a path that is not
/// UTF-8, makes the record unrecordable.
fn record(build: impl FnOnce() -> Option<OutsideRead>) {
    tip_reads::outside();
    if !matches!(*recording(), Recording::On(_)) {
        return;
    }
    let read = build();
    let mut recording = recording();
    match (read, &mut *recording) {
        (Some(read), Recording::On(reads)) => reads.push(read),
        (None, Recording::On(_)) => *recording = Recording::Unrecordable,
        _ => {},
    }
}

fn text(path: &Path) -> Option<String> { path.to_str().map(str::to_owned) }

fn variable_result(value: Option<&OsStr>) -> ReadResult {
    value.map_or(ReadResult::Absent, |value| {
        ReadResult::Read(digest(value.as_encoded_bytes()))
    })
}

fn digest(bytes: &[u8]) -> String { facts::hexadecimal(&Sha256::digest(bytes)) }

fn decision_staff_digest(staff: &DecisionStaff) -> Option<String> {
    serde_json::to_vec(staff).ok().map(|bytes| digest(&bytes))
}

fn read_result(result: Result<&[u8], ErrorKind>) -> ReadResult {
    match result {
        Ok(bytes) => ReadResult::Read(digest(bytes)),
        Err(ErrorKind::NotFound) => ReadResult::Absent,
        Err(kind) => ReadResult::Failed(kind.to_string()),
    }
}

fn list_folder(path: &Path) -> io::Result<Vec<FolderEntry>> {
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

fn folder_result(entries: Result<&[FolderEntry], ErrorKind>) -> ReadResult {
    entries.map_or_else(
        |kind| read_result(Err(kind)),
        |entries| {
            let mut listed: Vec<(&OsStr, PathKind)> = entries
                .iter()
                .map(|entry| (entry.name.as_os_str(), entry.kind))
                .collect();
            listed.sort_unstable_by(|left, right| left.0.cmp(right.0));
            let mut hasher = Sha256::new();
            for (name, kind) in listed {
                hasher.update(name.len().to_le_bytes());
                hasher.update(name.as_encoded_bytes());
                hasher.update([kind_code(kind)]);
            }
            ReadResult::Read(facts::hexadecimal(&hasher.finalize()))
        },
    )
}

const fn kind_code(kind: PathKind) -> u8 {
    match kind {
        PathKind::File => 0,
        PathKind::Folder => 1,
        PathKind::Link => 2,
        PathKind::Other => 3,
        PathKind::Absent => 4,
    }
}

fn read_kind(path: &Path, links: Links) -> PathKind {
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

fn read_executable(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

fn read_identity(path: &Path) -> io::Result<FileIdentity> {
    let metadata = fs::metadata(path)?;
    Ok(FileIdentity {
        size:              metadata.len(),
        modified:          metadata.mtime(),
        modified_fraction: metadata.mtime_nsec(),
    })
}

fn identity_result(identity: Result<&FileIdentity, ErrorKind>) -> ReadResult {
    identity.map_or_else(
        |kind| read_result(Err(kind)),
        |identity| {
            ReadResult::Read(format!(
                "{} {} {}",
                identity.size, identity.modified, identity.modified_fraction
            ))
        },
    )
}

fn program_result(output: Result<&Output, ErrorKind>, capture: Capture) -> ReadResult {
    output.map_or_else(
        |kind| read_result(Err(kind)),
        |output| {
            let mut hasher = Sha256::new();
            hasher.update(output.status.into_raw().to_le_bytes());
            if capture == Capture::StatusAndOutput {
                hasher.update(&output.stdout);
            }
            ReadResult::Read(facts::hexadecimal(&hasher.finalize()))
        },
    )
}
