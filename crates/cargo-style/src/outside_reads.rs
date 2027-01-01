//! Read inputs outside Git and the ledger. A follow memo cannot reuse these reads.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::fs::File;
use std::fs::FileType;
use std::fs::Metadata;
use std::fs::ReadDir;
use std::io;
use std::io::ErrorKind;
use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::process::Stdio;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::Digest;
use sha2::Sha256;

use crate::fact_store::FactCache;
use crate::sites;
use crate::tip_reads;
use crate::tip_view;
use crate::tip_view::WorkspaceMember;
use crate::tip_view::WorkspaceReadFailure;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

fn read_dir(path: &Path) -> io::Result<Vec<FolderEntry>> {
    tip_reads::outside();
    Ok(list_folder(fs::read_dir(path)?)?.value)
}

struct InputRead<T> {
    value:   T,
    certain: bool,
}

fn list_folder(entries: ReadDir) -> io::Result<InputRead<Vec<FolderEntry>>> {
    let mut certain = true;
    let mut value = Vec::new();
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type().map_or_else(
            |_| {
                certain = false;
                PathKind::Other
            },
            file_kind,
        );
        value.push(FolderEntry {
            name: entry.file_name(),
            path: entry.path(),
            kind,
        });
    }
    Ok(InputRead { value, certain })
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

/// The file system can give successive writes the same time. Only reuse older reads.
#[derive(Serialize, PartialEq, Eq)]
struct FileStamp {
    mode:     u32,
    device:   u64,
    inode:    u64,
    size:     u64,
    modified: i128,
    changed:  i128,
}

impl From<&Metadata> for FileStamp {
    fn from(metadata: &Metadata) -> Self {
        Self {
            mode:     metadata.mode(),
            device:   metadata.dev(),
            inode:    metadata.ino(),
            size:     metadata.size(),
            modified: i128::from(metadata.mtime()) * 1_000_000_000
                + i128::from(metadata.mtime_nsec()),
            changed:  i128::from(metadata.ctime()) * 1_000_000_000
                + i128::from(metadata.ctime_nsec()),
        }
    }
}

/// Three seconds cover file systems that round time down by up to two seconds.
/// A clock that moves backwards can still repeat a stamp.
const STAMP_MARGIN: Duration = Duration::from_secs(3);

impl FileStamp {
    fn stable_before(&self, start: SystemTime) -> bool {
        let Ok(elapsed) = start.duration_since(UNIX_EPOCH) else {
            return false;
        };
        let time = self.changed.max(self.modified);
        time < 0 || time.unsigned_abs() < elapsed.saturating_sub(STAMP_MARGIN).as_nanos()
    }
}

/// Each input uses the same operation on a retry and on the final uncached read.
trait InputHandle: Sized {
    fn open_input(path: &Path) -> io::Result<Self>;
    fn matches(&self, stamp: &FileStamp) -> io::Result<bool>;
}

impl InputHandle for File {
    fn open_input(path: &Path) -> io::Result<Self> { Self::open(path) }

    fn matches(&self, stamp: &FileStamp) -> io::Result<bool> {
        Ok(FileStamp::from(&self.metadata()?) == *stamp)
    }
}

impl InputHandle for ReadDir {
    fn open_input(path: &Path) -> io::Result<Self> { fs::read_dir(path) }

    // ReadDir has no portable metadata operation. The scan checks the path before and after.
    fn matches(&self, _: &FileStamp) -> io::Result<bool> { Ok(true) }
}

enum Reuse<T> {
    Found(T),
    ReadAgain,
}

#[derive(Eq, Hash, PartialEq)]
pub(crate) struct InputKey {
    pub(crate) kind: String,
    pub(crate) path: Vec<u8>,
}

pub(crate) struct Observation {
    pub(crate) stamp:  Vec<u8>,
    pub(crate) digest: Vec<u8>,
    pub(crate) value:  Vec<u8>,
}

impl Observation {
    fn checksum(scope: &str, key: &InputKey, stamp: &[u8], value: &[u8]) -> Vec<u8> {
        let mut digest = Sha256::new();
        for part in [
            env!("CARGO_STYLE_PROGRAM_VERSION").as_bytes(),
            scope.as_bytes(),
            key.kind.as_bytes(),
            &key.path,
            stamp,
            value,
        ] {
            sites::update_part(&mut digest, part);
        }
        digest.finalize().to_vec()
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static WRITERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static GIT_COMMANDS: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
    static READ_START: std::cell::Cell<Option<SystemTime>> = const { std::cell::Cell::new(None) };
    static LOADS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    pub(crate) static SAVE_ERROR: std::cell::Cell<Option<String>> = const { std::cell::Cell::new(None) };
    pub(crate) static SAVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static WAL_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static HELD_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn read_start() -> SystemTime {
    #[cfg(test)]
    {
        READ_START.get().unwrap_or_else(SystemTime::now)
    }
    #[cfg(not(test))]
    {
        SystemTime::now()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum WorkspaceSource<'a> {
    Checkout,
    Committed { commit: &'a str, tree: &'a str },
}

/// A scan consumes old rows. Only deleted paths and changed inputs need a write.
#[derive(Default)]
pub(crate) struct ObservedInputs {
    database:           Option<PathBuf>,
    database_folder:    Option<PathBuf>,
    complete_selection: bool,
    scope:              String,
    unused:             HashMap<InputKey, Observation>,
    reused:             HashMap<InputKey, Observation>,
    changed:            HashMap<InputKey, Observation>,
}

impl ObservedInputs {
    pub(crate) fn open(unit: &str, cache: &mut FactCache) -> Self {
        let database = cache.observation_path();
        Self {
            database_folder: database
                .as_deref()
                .and_then(Path::parent)
                .and_then(|path| path.canonicalize().ok()),
            database,
            scope: unit.to_owned(),
            unused: cache.observations(unit),
            ..Self::default()
        }
    }

    pub(crate) const fn begin_selection(&mut self) { self.complete_selection = false; }

    pub(crate) const fn finish_selection(&mut self) { self.complete_selection = true; }

    pub(crate) fn save(mut self) {
        let Some(database) = self.database else {
            return;
        };
        self.unused.retain(|key, _| {
            self.complete_selection
                && fs::metadata(OsStr::from_bytes(&key.path))
                    .is_err_and(|error| error.kind() == ErrorKind::NotFound)
        });
        if !self.changed.is_empty() || !self.unused.is_empty() {
            FactCache::save_observations(&database, &self.scope, &self.changed, &self.unused);
        }
    }

    pub(crate) fn folder(&mut self, folder: &Path) -> io::Result<Vec<FolderEntry>> {
        if self.scope.is_empty() {
            return read_dir(folder);
        }
        let entries = self.observe("folder", folder, read_start(), |_, entries| {
            // Two parent renames during enumeration can still hide a change.
            let scan = list_folder(entries)?;
            Ok(InputRead {
                certain: scan.certain,
                value:   scan
                    .value
                    .into_iter()
                    .map(|entry| (entry.name, entry.kind))
                    .collect::<Vec<_>>(),
            })
        })?;
        Ok(entries
            .into_iter()
            .map(|(name, kind)| FolderEntry {
                path: folder.join(&name),
                name,
                kind,
            })
            .collect())
    }

    pub(crate) fn file<T: Serialize + DeserializeOwned>(
        &mut self,
        kind: &str,
        path: &Path,
        parse: impl Fn(Vec<u8>) -> T,
    ) -> io::Result<T> {
        if self.scope.is_empty() {
            return read(path).map(parse);
        }
        self.observe(kind, path, read_start(), |_, mut file: File| {
            let mut bytes = Vec::new();
            let _ = file.read_to_end(&mut bytes)?;
            Ok(InputRead {
                value:   parse(bytes),
                certain: true,
            })
        })
    }

    /// The caller checks every manifest object before it can reuse the workspace layout.
    pub(crate) fn workspace(
        &mut self,
        root: &Path,
        source: WorkspaceSource<'_>,
        manifests: &BTreeMap<String, String>,
    ) -> Result<Vec<WorkspaceMember>, WorkspaceReadFailure> {
        let Ok(root) = std::path::absolute(root) else {
            return tip_view::workspace_members(manifests);
        };
        if self.scope.is_empty() {
            return tip_view::workspace_members(manifests);
        }
        let mut digest = Sha256::new();
        let kind = match source {
            WorkspaceSource::Committed { commit, tree } => {
                sites::update_part(&mut digest, commit.as_bytes());
                sites::update_part(&mut digest, tree.as_bytes());
                "committed_workspace"
            },
            WorkspaceSource::Checkout => "checkout_workspace",
        };
        for (directory, text) in manifests {
            sites::update_part(&mut digest, directory.as_bytes());
            sites::update_part(&mut digest, text.as_bytes());
        }
        let stamp = digest.finalize().to_vec();
        let key = InputKey {
            kind: kind.to_owned(),
            path: root.into_os_string().into_encoded_bytes(),
        };
        if let Reuse::Found(members) = self.reuse(&key, &stamp) {
            return Ok(members);
        }
        #[cfg(test)]
        LOADS.with_borrow_mut(|loads| loads.push(kind.to_owned()));
        let members = tip_view::workspace_members(manifests)?;
        if let Ok(value) = serde_json::to_vec(&members) {
            self.remember(key, stamp, value);
        }
        Ok(members)
    }

    fn reuse<T: DeserializeOwned>(&mut self, key: &InputKey, stamp: &[u8]) -> Reuse<T> {
        let Some(row) = self
            .changed
            .get(key)
            .or_else(|| self.reused.get(key))
            .or_else(|| self.unused.get(key))
        else {
            return Reuse::ReadAgain;
        };
        if row.stamp != stamp
            || row.digest != Observation::checksum(&self.scope, key, stamp, &row.value)
        {
            return Reuse::ReadAgain;
        }
        let Ok(value) = serde_json::from_slice(&row.value) else {
            return Reuse::ReadAgain;
        };
        if let Some((key, row)) = self.unused.remove_entry(key) {
            let _ = self.reused.insert(key, row);
        }
        Reuse::Found(value)
    }

    fn remember(&mut self, key: InputKey, stamp: Vec<u8>, value: Vec<u8>) {
        let digest = Observation::checksum(&self.scope, &key, &stamp, &value);
        let _ = self.unused.remove(&key);
        let _ = self.changed.insert(
            key,
            Observation {
                stamp,
                digest,
                value,
            },
        );
    }

    fn observe<T: Serialize + DeserializeOwned, H: InputHandle>(
        &mut self,
        kind: &str,
        path: &Path,
        start: SystemTime,
        load: impl Fn(&Path, H) -> io::Result<InputRead<T>>,
    ) -> io::Result<T> {
        #[cfg(test)]
        let load = |path: &Path, file| {
            LOADS.with_borrow_mut(|loads| loads.push(kind.to_owned()));
            load(path, file)
        };
        let fallback = || load(path, H::open_input(path)?).map(|read| read.value);
        let Ok(absolute) = std::path::absolute(path) else {
            return fallback();
        };
        let key = InputKey {
            kind: kind.to_owned(),
            path: absolute.into_os_string().into_encoded_bytes(),
        };
        for _ in 0..3 {
            let resolved = match canonicalize(path) {
                Ok(resolved) => resolved,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    if matches!(self.reuse::<()>(&key, b"absent"), Reuse::ReadAgain) {
                        self.remember(key, b"absent".to_vec(), b"null".to_vec());
                    }
                    return Err(error);
                },
                Err(_) => return fallback(),
            };
            // SQLite changes this directory when it creates or removes its WAL files.
            if kind == "folder" && self.database_folder.as_deref() == Some(resolved.as_path()) {
                return fallback();
            }
            let Ok(metadata) = fs::metadata(&resolved) else {
                continue;
            };
            let before = FileStamp::from(&metadata);
            let handle = match H::open_input(&resolved)
                .and_then(|handle| handle.matches(&before).map(|matches| (handle, matches)))
            {
                Ok((handle, true)) => handle,
                Ok((_, false)) => continue,
                Err(error) => {
                    if canonicalize(path).is_ok_and(|current| current == resolved)
                        && fs::metadata(&resolved).is_ok_and(|now| FileStamp::from(&now) == before)
                    {
                        return Err(error);
                    }
                    continue;
                },
            };
            let Ok(stamp) = serde_json::to_vec(&(resolved.as_os_str().as_bytes(), &before)) else {
                return fallback();
            };
            let result = match self.reuse(&key, &stamp) {
                Reuse::Found(value) => Ok(InputRead {
                    value,
                    certain: false,
                }),
                Reuse::ReadAgain => load(&resolved, handle),
            };
            if !fs::metadata(&resolved).is_ok_and(|after| before == FileStamp::from(&after)) {
                continue;
            }
            let read = match result {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                other => other?,
            };
            if read.certain
                && before.stable_before(start)
                && let Ok(value) = serde_json::to_vec(&read.value)
            {
                self.remember(key, stamp, value);
            }
            return Ok(read.value);
        }
        fallback()
    }
}

#[cfg(test)]
#[path = "../tests/support/search.rs"]
mod search;

#[cfg(test)]
mod tests {
    use std::env;
    use std::error::Error;
    use std::ffi::OsStr;
    use std::fs;
    use std::fs::File;
    use std::fs::Metadata;
    use std::io;
    use std::io::ErrorKind;
    use std::io::Read as _;
    use std::io::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;
    use std::process::ExitCode;
    use std::process::Output;
    use std::time::Duration;
    use std::time::SystemTime;

    use rusqlite::Connection;
    use serde_json::Value;

    use super::FileStamp;
    use super::GIT_COMMANDS;
    use super::HELD_CHECKS;
    use super::InputRead;
    use super::LOADS;
    use super::ObservedInputs;
    use super::READ_START;
    use super::SAVES;
    use super::WRITERS;
    use crate::finding_source::FindingSource;
    use crate::sites::Catalog;
    use crate::state_directory::STATE_DIRECTORY;
    use crate::test_process;

    fn later() -> SystemTime { SystemTime::UNIX_EPOCH + Duration::from_secs(4_000_000_000) }

    fn open_inputs(root: &Path, unit: &str) -> ObservedInputs {
        let mut cache = crate::fact_store::FactCache::open_existing(&root.join(".git"));
        ObservedInputs::open(unit, &mut cache)
    }

    #[test]
    fn file_stamps_need_more_than_three_seconds() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let mut stamp = FileStamp {
            mode:     0,
            device:   0,
            inode:    0,
            size:     0,
            modified: 6_999_999_999,
            changed:  6_999_999_999,
        };
        assert!(stamp.stable_before(start));
        stamp.changed = 7_000_000_000;
        assert!(!stamp.stable_before(start));
        stamp.changed = 6_999_999_999;
        stamp.modified = 7_000_000_001;
        assert!(!stamp.stable_before(start));
    }

    fn check_stamps(root: &Path) -> Result<(), Box<dyn Error>> {
        fs::create_dir(root)?;
        drop(gix::init(root)?);
        let rules = root.join("rules");
        fs::create_dir(&rules)?;
        fs::write(rules.join("rule.md"), "rule")?;
        let state = open_inputs(root, "rules")
            .database
            .ok_or("missing database path")?;
        let parent = state.parent().ok_or("missing database folder")?;
        fs::create_dir_all(parent.parent().ok_or("missing state directory")?)?;
        symlink(&rules, parent)?;
        assert!(!state.exists());
        READ_START.set(Some(later()));
        let mut inputs = open_inputs(root, "rules");
        assert_eq!(inputs.folder(&rules)?.len(), 1);
        assert_eq!(LOADS.take(), ["folder"]);
        assert!(inputs.changed.is_empty());
        fs::remove_file(parent)?;
        let file = root.join("decision.md");
        fs::write(&file, "first")?;
        fs::File::open(&file)?.set_modified(SystemTime::UNIX_EPOCH)?;
        let tick = file.metadata()?.modified()?;
        let later = later();
        let request = |start| {
            READ_START.set(Some(start));
            let mut inputs = open_inputs(root, "unit");
            let value = inputs.file("decision", &file, std::convert::identity)?;
            inputs.save();
            Ok::<_, Box<dyn Error>>(value)
        };
        let first = request(tick)?;
        let before = LOADS.take();
        assert_eq!(request(later)?, first);
        assert_eq!(LOADS.take(), before);
        assert_eq!(request(later)?, first);
        assert_eq!(LOADS.take(), [] as [std::string::String; 0]);
        let ctime =
            |m: &Metadata| i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec());
        let previous = file.metadata()?;
        fs::write(&file, "other")?;
        fs::File::open(&file)?.set_modified(tick)?;
        let metadata = file.metadata()?;
        let edited = FileStamp::from(&metadata);
        assert_eq!(metadata.modified()?, tick);
        assert_eq!(edited.changed, ctime(&metadata));
        if ctime(&previous) == ctime(&metadata) {
            // A coarse clock cannot distinguish these writes. The real start excludes both.
            assert!(!edited.stable_before(tick));
        } else {
            assert_eq!(request(later)?, fs::read(&file)?);
        }
        check_parent_link(root, later)?;
        check_removal(root)?;
        check_writers(root)
    }

    thread_local! {
        static REDIRECT: std::cell::Cell<Option<ErrorKind>> = const { std::cell::Cell::new(None) };
    }

    struct Redirect(Vec<u8>);

    impl super::InputHandle for Redirect {
        fn open_input(path: &Path) -> io::Result<Self> {
            if let Some(error) = REDIRECT.take() {
                let root = path
                    .ancestors()
                    .nth(2)
                    .ok_or_else(|| io::Error::other("missing root"))?;
                let link = root.join("parent");
                fs::remove_file(&link)?;
                symlink(root.join("a"), link)?;
                return Err(error.into());
            }
            fs::read(path).map(Self)
        }

        fn matches(&self, _: &FileStamp) -> io::Result<bool> { Ok(true) }
    }

    fn check_parent_link(root: &Path, later: SystemTime) -> Result<(), Box<dyn Error>> {
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir(&a)?;
        fs::create_dir(&b)?;
        fs::write(a.join("proposal"), "original")?;
        fs::write(b.join("proposal"), "alternate")?;
        let link = root.join("parent");
        symlink(&a, &link)?;
        let path = link.join("proposal");
        let mut scan = open_inputs(root, "links");
        let value = scan.observe("decision", &path, later, |resolved, mut file: File| {
            fs::remove_file(&link)?;
            symlink(&b, &link)?;
            let mut value = Vec::new();
            let _ = file.read_to_end(&mut value)?;
            assert_eq!(value, fs::read(resolved)?);
            fs::remove_file(&link)?;
            symlink(&a, &link)?;
            Ok(InputRead {
                value,
                certain: true,
            })
        })?;
        assert_eq!(value, fs::read(&path)?);
        scan.save();
        fs::remove_file(&link)?;
        symlink(&b, &link)?;
        let mut scan = open_inputs(root, "links");
        assert_eq!(
            scan.file("decision", &path, std::convert::identity)?,
            fs::read(&path)?
        );
        let retried = scan.observe("load", &path, later, |resolved, handle: Redirect| {
            if resolved == b.join("proposal").canonicalize()? {
                fs::remove_file(&link)?;
                symlink(&a, &link)?;
                return Err(ErrorKind::NotFound.into());
            }
            Ok(InputRead {
                value:   handle.0,
                certain: true,
            })
        })?;
        assert_eq!(retried, b"original");
        fs::remove_file(&link)?;
        symlink(&b, &link)?;
        for error in [ErrorKind::NotFound, ErrorKind::PermissionDenied] {
            REDIRECT.set(Some(error));
            let value = scan.observe("retry", &path, later, |_, handle: Redirect| {
                Ok(InputRead {
                    value:   handle.0,
                    certain: true,
                })
            })?;
            assert_eq!(value, b"original");
            fs::remove_file(&link)?;
            symlink(&b, &link)?;
        }
        Ok(())
    }

    fn check_removal(root: &Path) -> Result<(), Box<dyn Error>> {
        let archive = root.join("archive");
        let fifo = test_process::output(Command::new("mkfifo").arg(&archive))?;
        assert!(fifo.status.success());
        let mut scan = open_inputs(root, "archive");
        assert_eq!(
            scan.folder(&archive).err().map(|error| error.kind()),
            fs::read_dir(&archive).err().map(|error| error.kind())
        );
        fs::remove_file(&archive)?;
        fs::create_dir(&archive)?;
        let path = archive.join("new.md");
        let open = || open_inputs(root, "archive");
        let mut scan = open();
        let error = scan
            .file("decision", &path, std::convert::identity)
            .err()
            .ok_or("expected missing file")?;
        assert_eq!(error.kind(), ErrorKind::NotFound);
        scan.save();
        fs::write(&path, "decision")?;
        let mut scan = open();
        assert_eq!(
            scan.file("decision", &path, std::convert::identity)?,
            fs::read(&path)?
        );
        let entries = scan.folder(&archive)?;
        scan.save();
        let count = open().unused.len();
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o0))?;
        let mut scan = open();
        assert!(scan.folder(&archive).is_err());
        scan.save();
        assert_eq!(open().unused.len(), count);
        let mut scan = open();
        assert!(scan.folder(&archive).is_err());
        scan.finish_selection();
        scan.save();
        assert_eq!(open().unused.len(), count);
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o700))?;
        assert_eq!(open().folder(&archive)?.len(), entries.len());
        fs::remove_file(&path)?;
        open().save();
        assert_eq!(open().unused.len(), count);
        let mut scan = open();
        scan.finish_selection();
        scan.save();
        assert_eq!(open().unused.len() + 1, count);
        fs::File::open(&archive)?.set_modified(SystemTime::UNIX_EPOCH)?;
        assert!(open().folder(&archive)?.is_empty());
        fs::write(&path, "parent file")?;
        let mut scan = open();
        let child = path.join("child");
        let failure = scan
            .file("decision", &child, std::convert::identity)
            .err()
            .ok_or("expected parent file error")?;
        assert_eq!(failure.kind(), ErrorKind::NotADirectory);
        assert!(scan.changed.is_empty());
        Ok(())
    }

    fn check_writers(root: &Path) -> Result<(), Box<dyn Error>> {
        let path = root.join("conflict");
        let open = || open_inputs(root, "writers");
        let read = |scan: &mut ObservedInputs| scan.file("decision", &path, std::convert::identity);
        let mut older = open();
        fs::write(&path, "old")?;
        let old = read(&mut older)?;
        let mut newer = open();
        fs::write(&path, "current")?;
        let current = read(&mut newer)?;
        assert_ne!(old, current);
        newer.save();
        older.save();
        assert_eq!(read(&mut open())?, fs::read(&path)?);

        let state = open().database.ok_or("missing database path")?;
        let database = Connection::open(&state)?;
        database.execute_batch("BEGIN IMMEDIATE")?;
        let mut scan = open();
        assert_eq!(read(&mut scan)?, current);
        scan.save();
        database.execute_batch("ROLLBACK")?;
        drop(database);
        fs::set_permissions(&state, fs::Permissions::from_mode(0o400))?;
        let mut scan = open();
        assert_eq!(read(&mut scan)?, current);
        scan.save();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o600))?;
        let mut recovered = open();
        assert_eq!(read(&mut recovered)?, current);
        assert!(!recovered.changed.is_empty());
        recovered.save();
        let _ = LOADS.take();
        assert_eq!(read(&mut open())?, current);
        assert_eq!(LOADS.take(), [] as [std::string::String; 0]);
        Ok(())
    }

    type TestResult<T = ()> = Result<T, Box<dyn Error>>;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Fixture {
        Git,
        State,
        History,
        Objects,
        RemoteOwner,
    }

    fn observations<const N: usize>(
        fixture: Fixture,
        run: impl FnOnce(&Path, &str, &dyn Fn() -> ExitCode) -> TestResult,
        check: impl FnOnce([&[u8]; N]) -> TestResult,
    ) -> TestResult {
        let thread = std::thread::current();
        let marker = format!("checked {}", thread.name().ok_or("missing test name")?);
        if let Some(unit) = env::var_os("CARGO_STYLE_TEST_OBSERVATION_ROOT") {
            let state = env::var_os(STATE_DIRECTORY).ok_or("missing fixture state")?;
            READ_START.set(Some(later()));
            let id = unit.to_str().ok_or("invalid fixture unit")?;
            let repo = ["--repo", "repo", "--ledger", "ledger.sqlite"];
            let args = ["--unit", id, "--state", "state.json"];
            let request = || crate::next::run(repo.into_iter().chain(args).map(Into::into));
            run(Path::new(&state), id, &request)?;
            writeln!(io::stderr().lock(), "{marker}")?;
            return Ok(());
        }
        let directory = test_process::private_directory("style-next-count-");
        let mut child = match fixture {
            Fixture::RemoteOwner => remote_child(directory.path())?,
            _ => decision_child(directory.path(), fixture)?,
        };
        let output = successful(&mut child)?;
        // The harness also succeeds when --exact selects zero tests.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.lines().any(|line| line == marker),
            "missing {marker}"
        );
        let replies: Vec<_> = output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| line.starts_with(b"{"))
            .collect();
        let replies = replies.try_into().map_err(|_| "unexpected reply count")?;
        check(replies)
    }

    fn fixture_writer(path: &Path) -> rusqlite::Result<Connection> {
        let connection = Connection::open(path)?;
        connection.execute_batch("PRAGMA synchronous=OFF")?;
        Ok(connection)
    }

    fn fresh_selection(store: &Connection, request: &dyn Fn() -> ExitCode) -> TestResult {
        // Keep the schema and the WAL connection. Clear every table, including optional caches.
        let clear: String = store.query_row(
            r#"SELECT group_concat(printf('DELETE FROM "%w";', name), '')
               FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*'"#,
            [],
            |row| row.get(0),
        )?;
        store.execute_batch(&format!(
            "BEGIN; {clear} COMMIT; PRAGMA wal_checkpoint(TRUNCATE);"
        ))?;
        assert_eq!(request(), ExitCode::SUCCESS);
        Ok(())
    }

    const FIXTURE_NAME: &str = "decision-in-former-store";

    // The recorded Git index and loose objects use standard base64.
    fn git_bytes(value: &str) -> TestResult<Vec<u8>> {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut bytes = Vec::new();
        let mut bits = 0;
        let mut buffer = 0_u16;
        for byte in value.trim_end_matches('=').bytes() {
            let digit = ALPHABET
                .iter()
                .position(|&b| b == byte)
                .ok_or("invalid Git bytes")?;
            buffer = (buffer << 6) | u16::try_from(digit)?;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                bytes.push((buffer >> bits).to_le_bytes()[0]);
            }
        }
        Ok(bytes)
    }

    // Each nextest process copies the same recorded inputs into its private directory.
    fn restore_inputs(root: &Path, fixed: &Path, fixture: Fixture) -> TestResult {
        #[derive(serde::Deserialize)]
        struct Snapshot {
            files: std::collections::BTreeMap<String, (String, Value)>,
        }
        let snapshot = fixed.join("decision-stores.json.gz");
        let output = successful(Command::new("gzip").arg("-dc").arg(snapshot))?;
        let snapshot: Snapshot = serde_json::from_slice(&output.stdout)?;
        let repo = root.join(FIXTURE_NAME).join("repo");
        let objects = repo.join(".git/objects");
        let location = root.to_str().ok_or("invalid fixture root")?;
        for (relative, (kind, value)) in snapshot.files {
            let path = root.join(&relative);
            if Path::new(&relative).starts_with("decision-for-other-production")
                || (matches!(fixture, Fixture::Objects | Fixture::History)
                    && !path.starts_with(&repo))
            {
                continue;
            }
            if !Path::new(&relative)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
            {
                return Err("invalid fixture path".into());
            }
            let Some(value) = value.as_str() else {
                return Err(format!("invalid {kind} entry at {relative}").into());
            };
            let mut value = value.replace("@FIXTURE@", location);
            if relative == "staff.json" && cfg!(target_os = "macos") {
                value = value.replace(r#""machine": "natedev""#, r#""machine": "mac""#);
            }
            match kind.as_str() {
                "directory" => fs::create_dir_all(&path)?,
                "text" => fs::write(&path, value)?,
                "bytes" => fs::write(&path, git_bytes(&value)?)?,
                "sql" => {
                    let ledger = fixture_writer(&path)?;
                    ledger.execute_batch("PRAGMA foreign_keys=OFF")?;
                    ledger.execute_batch(&value)?;
                },
                _ => return Err(format!("unsupported fixture kind {kind:?} at {relative}").into()),
            }
            if (fixture == Fixture::Git
                || fixture == Fixture::Objects && path.starts_with(&objects))
                && let Ok(tail) = path.strip_prefix(&repo)
            {
                let copy = root.join("other").join(tail);
                if kind == "directory" {
                    fs::create_dir_all(copy)?;
                } else {
                    let _ = fs::copy(path, copy)?;
                }
            }
        }
        Ok(())
    }

    fn decision_child(root: &Path, fixture: Fixture) -> TestResult<Command> {
        let fixed = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixed/next");
        restore_inputs(root, &fixed, fixture)?;
        let config = root.join("home/.claude/config");
        let build = root.join("build");
        fs::create_dir_all(&config)?;
        fs::create_dir(root.join("temp"))?;
        fs::create_dir(&build)?;
        let roots = format!("roots.build={}\n", build.display());
        fs::write(config.join("build_folders.conf"), roots)?;
        let folder = root.join(FIXTURE_NAME);
        let data = serde_json::from_slice(&fs::read(fixed.join("decision-stores.json"))?)?;
        let mut child = fixture_child(root, FIXTURE_NAME, &data)?;
        if !matches!(fixture, Fixture::History | Fixture::Objects) {
            fixture_writer(&folder.join("ledger.sqlite"))?.execute_batch(
                r#"INSERT INTO judgments (rule,rule_blob,input_scope,input_fingerprint,path,"commit",
                     verdict,verdict_detail,ticket,worker,recorded_at)
                   SELECT rule,rule_blob,'file','prior',path,(SELECT tip FROM sync),
                     'held','','fixture','fixture','2024-01-01' FROM held_findings;
                   INSERT INTO held_findings (finding_id, rule, path, line, text, kind, before, after,
                        rule_blob, ticket, state, proposal, created_at, updated_at, anchor_commit)
                   SELECT 'closed',rule,path,line,text,kind,before,after,rule_blob,ticket,
                        'waived',proposal,created_at,updated_at,anchor_commit FROM held_findings"#,
            )?;
        }
        let _ = child.env("STAFF_FILE", root.join("staff.json"));
        let repo = folder.join("repo");
        if fixture == Fixture::Git {
            let _ = child.env("GIT_DIR", root.join("other/.git"));
        } else {
            let state = repo.join("state");
            fs::create_dir_all(state.join("repo"))?;
            let _ = child.env(STATE_DIRECTORY, state);
            if fixture == Fixture::Objects {
                let _ = child.env("GIT_OBJECT_DIRECTORY", root.join("other/.git/objects"));
            }
        }
        Ok(child)
    }

    fn remote_child(root: &Path) -> TestResult<Command> {
        let case = "legacy-decision-from-natedev";
        let fixture = successful(&mut crate::fixed::command(root, "next/remote-staff")?)?;
        let data = serde_json::from_slice(&fixture.stdout)?;
        let mut child = fixture_child(root, case, &data)?;
        let folder = root.join(case);
        let paths = super::search::path()?;
        let bins = std::iter::once(folder.join("bin"));
        let path = env::join_paths(bins.chain(env::split_paths(&paths)))?;
        let _ = child
            .env_remove("STAFF_FILE")
            .env_remove("STAFF_CONFIG")
            .env("PATH", path)
            .env("HOME", folder.join("home"))
            .env("CONF_DIR", folder.join("config"));
        Ok(child)
    }

    fn fixture_child(root: &Path, name: &str, data: &Value) -> TestResult<Command> {
        let cases = data.as_array().ok_or("missing fixture cases")?;
        let case = cases
            .iter()
            .find(|case| case["name"] == name)
            .ok_or("missing decision case")?;
        let folder = root.join(name);
        let unit = case["unit"].as_str().ok_or("missing unit")?;
        let mut child = Command::new(env::current_exe()?);
        let _ = child
            .env_remove("GIT_DIR")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .args(["--quiet", "--exact"])
            .arg(std::thread::current().name().ok_or("missing test name")?)
            .current_dir(&folder)
            .env("CARGO_STYLE_TEST_OBSERVATION_ROOT", unit)
            .env(STATE_DIRECTORY, root.join("store"))
            .env("PATH", super::search::path()?)
            .env("HOME", root.join("home"))
            .env("CONF_DIR", root.join("home/.claude/config"))
            .env("TMPDIR", root.join("temp"))
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("SHOWRUNNER_STATE_DIR", folder.join("showrunners"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        Ok(child)
    }

    fn successful(child: &mut Command) -> io::Result<Output> {
        let output = test_process::output(child)?;
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output)
    }

    #[test]
    fn next_observes_remote_owner_change() -> TestResult {
        observations::<3>(
            Fixture::RemoteOwner,
            |state, _, request| check_owner(&state.join("repo/selection.sqlite"), request),
            |[cold, warm, repaired]| {
                let starts = |reply: &[u8]| -> TestResult<bool> {
                    let reply: Value = serde_json::from_slice(reply)?;
                    Ok(reply["effects"]
                        .as_array()
                        .ok_or("missing effects")?
                        .iter()
                        .any(|effect| effect["kind"] == "start"))
                };
                assert!(starts(cold)?);
                assert!(!starts(warm)?);
                assert_eq!(warm, repaired);
                Ok(())
            },
        )
    }

    fn check_owner(database: &Path, request: &dyn Fn() -> ExitCode) -> TestResult {
        assert_eq!(request(), ExitCode::SUCCESS);
        let decision = env::current_dir()?.join("registered-proposals/decision.md");
        let row: Vec<u8> = Connection::open(database)?.query_row(
                    "SELECT value FROM observed_input WHERE kind='decision' AND path=?1 AND stamp!=CAST('absent' AS BLOB)",
                    [decision.as_os_str().as_encoded_bytes()], |row| row.get(0))?;
        let parsed: Value = serde_json::from_slice(&row)?;
        assert!(parsed["sha256"].is_string());
        let snapshot = Path::new("bin/staff-snapshot.json");
        let mut staff: Value = serde_json::from_slice(&fs::read(snapshot)?)?;
        let rows = staff["rows"].as_array_mut().ok_or("no staff")?;
        let parent = rows
            .iter()
            .find(|row| row["kind"] == "showrunner" && row["name"] != "sample-style")
            .ok_or("no former owner")?["id"]
            .clone();
        let proposer = rows
            .iter_mut()
            .find(|row| row["name"] == "moved-names")
            .ok_or("missing proposer")?;
        assert_ne!(proposer["parent"], parent);
        proposer["parent"] = parent;
        fs::write(snapshot, serde_json::to_vec(&staff)?)?;
        let changed = request();
        fs::remove_file(database)?;
        assert_eq!(changed, request());
        Ok(())
    }

    #[test]
    fn next_checks_history_changes() -> TestResult {
        observations::<0>(Fixture::History, |_, _, _| check_history(None), |_| Ok(()))
    }

    #[test]
    fn next_checks_alternate_objects() -> TestResult {
        observations::<0>(
            Fixture::Objects,
            |_, _, _| {
                let objects =
                    env::var_os("GIT_OBJECT_DIRECTORY").ok_or("missing alternate objects")?;
                check_history(Some(Path::new(&objects)))
            },
            |_| Ok(()),
        )
    }

    fn check_history(alternate: Option<&Path>) -> TestResult {
        let repo = Path::new("repo");
        let git = |args: &[&str]| -> TestResult<String> {
            let output = successful(test_process::git_command().arg("-C").arg(repo).args(args))?;
            Ok(String::from_utf8(output.stdout)?.trim().to_owned())
        };
        let tip = git(&["rev-parse", "HEAD"])?;
        let tree = git(&["show", "-s", "--format=%T", "HEAD"])?;
        let check = |expected: usize| -> TestResult {
            let mut source = FindingSource::open(repo)?;
            assert_eq!(source.tree_id(&tip)?, tree);
            let ranges = |source: &FindingSource<'_>| {
                (
                    source
                        .paths_deleted_since(&tip, &tip)
                        .map_err(|error| error.to_string()),
                    source
                        .changes_since(&tip, &tip)
                        .map_err(|error| error.to_string()),
                )
            };
            let original = ranges(&source);
            if alternate.is_some() {
                assert!(original.0.is_err(), "{original:?}");
            } else {
                assert!(original.0.is_ok() && original.1.is_ok(), "{original:?}");
            }
            source.observe_tip(&tip);
            let _ = GIT_COMMANDS.take();
            assert_eq!(ranges(&source), original);
            let commands = GIT_COMMANDS.take();
            for name in ["diff", "log"] {
                assert_eq!(
                    commands.iter().filter(|&&command| command == name).count(),
                    expected,
                    "{commands:?}"
                );
            }
            Ok(())
        };
        if let Some(objects) = alternate {
            let (prefix, suffix) = tree.split_at(2);
            let object = objects.join(prefix).join(suffix);
            fs::remove_file(&object)?;
            check(1)?;
            fs::write(object, b"damaged tree")?;
            return check(1);
        }
        check(0)?;
        let replacement = git(&["commit-tree", &tree, "-m", "Replacement"])?;
        for (path, id) in [
            (repo.join(".git/shallow"), &tip),
            (repo.join(".git/info/grafts"), &tip),
            (repo.join(".git/refs/replace").join(&tip), &replacement),
        ] {
            fs::create_dir_all(path.parent().ok_or("missing parent")?)?;
            fs::write(&path, format!("{id}\n"))?;
            check(1)?;
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn same_replies([fresh, first, second]: [&[u8]; 3]) {
        assert_eq!(first, fresh);
        assert_eq!(second, fresh);
    }

    #[test]
    fn next_reuses_and_repairs_observations_with_git_dir() -> TestResult {
        observations(
            Fixture::Git,
            |state, _, request| {
                check_stamps(&state.with_file_name("inputs"))?;
                let _ = LOADS.take();
                check_reuse(state, request, Fixture::Git)
            },
            |replies| {
                same_replies(replies);
                Ok(())
            },
        )
    }

    #[test]
    fn next_reuses_and_repairs_observations_with_local_state() -> TestResult {
        observations(
            Fixture::State,
            |state, _, request| check_reuse(state, request, Fixture::State),
            |replies| {
                same_replies(replies);
                Ok(())
            },
        )
    }

    fn check_reuse(state: &Path, request: &dyn Fn() -> ExitCode, fixture: Fixture) -> TestResult {
        assert_eq!(request(), ExitCode::SUCCESS);
        let first = LOADS.take();
        for kind in [
            "decision",
            "registry",
            "production",
            "folder",
            "global_rule",
            "local_rule",
            "committed_workspace",
        ] {
            assert!(first.iter().any(|name| name == kind), "{first:?}");
        }
        let saves = SAVES.get();
        assert!(WRITERS.take() > 0);
        let _ = GIT_COMMANDS.take();
        let held = HELD_CHECKS.get();
        assert_eq!(request(), ExitCode::SUCCESS);
        assert!(HELD_CHECKS.get() > held);
        assert_eq!(LOADS.take(), [] as [std::string::String; 0]);
        assert_eq!(SAVES.get(), saves);
        assert_eq!(WRITERS.take(), 0);
        let commands = GIT_COMMANDS.take();
        assert!(!state.join("other/selection.sqlite").exists());
        let store = fixture_writer(&state.join("repo/selection.sqlite"))?;
        check_damaged_decision(&store, request)?;
        if fixture == Fixture::State {
            assert!(
                !commands.contains(&"diff") && !commands.contains(&"log"),
                "{commands:?}"
            );
        }
        Ok(())
    }

    fn check_damaged_decision(database: &Connection, request: &dyn Fn() -> ExitCode) -> TestResult {
        let row = || {
            database.query_row(
                "SELECT value, digest FROM observed_input
                 WHERE kind='decision' AND stamp != CAST('absent' AS BLOB)",
                [],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
        };
        let original = row()?;
        let mut content: Value = serde_json::from_slice(&original.0)?;
        content["sha256"] = "0".repeat(64).into();
        let damaged = serde_json::to_vec(&content)?;
        assert_ne!(damaged, original.0);
        let _ = database.execute(
            "UPDATE observed_input SET value=?1, digest=zeroblob(32) WHERE kind='decision' AND digest=?2",
            rusqlite::params![damaged, original.1],
        )?;
        assert_eq!(row()?.0, damaged);
        let _ = super::WAL_COPIES.take();
        assert_eq!(request(), ExitCode::SUCCESS);
        assert_eq!(super::WAL_COPIES.take(), 1);
        assert_eq!(LOADS.take(), ["decision"]);
        assert_eq!(row()?, original);
        Ok(())
    }

    fn open_store(state: &Path) -> TestResult<Connection> {
        fs::create_dir_all(state.join("repo"))?;
        let store = fixture_writer(&state.join("repo/selection.sqlite"))?;
        store.execute_batch("PRAGMA journal_mode=WAL")?;
        Ok(store)
    }

    #[test]
    fn next_resumes_without_observation_writes() -> TestResult {
        observations::<3>(
            Fixture::State,
            |state, unit, request| {
                let store = open_store(state)?;
                assert_eq!(request(), ExitCode::SUCCESS);
                let archive = env::current_dir()?.join("former-proposals/archive");
                let stamp: Vec<u8> = store.query_row(
                    "SELECT stamp FROM observed_input WHERE kind='folder' AND path=?1",
                    [archive.as_os_str().as_encoded_bytes()],
                    |row| row.get(0),
                )?;
                assert_eq!(stamp, b"absent");
                let ledger = Path::new("ledger.sqlite");
                let saved = Path::new("unassigned.sqlite");
                let _ = fs::copy(ledger, saved)?;
                let assigned = fixture_writer(ledger)?;
                let _ = assigned.execute(
                    r"INSERT INTO tickets (id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,
                            state,branch,checkpoint,created_at,updated_at,base,proposal,finding_ids)
                       SELECT '1',?1,'proposal','names','','crates/alpha',json_array(path),'[]',
                            json_array(rule),json_object(rule,rule_blob),'assigned','refs/heads/style-unit',
                            '','2026-12-27','2026-12-27',(SELECT tip FROM sync),proposal,json_array(finding_id)
                       FROM held_findings WHERE state='filed'",
                    [unit],
                )?;
                assigned.execute_batch(
                    "INSERT INTO ticket_reservations SELECT id,json_object('base',base,
             'paths',json_array(json_array(json_extract(files,'$[0]'),'source')),
             'roots',json_array()) FROM tickets WHERE id='1';",
                )?;
                drop(assigned);
                let _ = WRITERS.take();
                assert_eq!(request(), ExitCode::SUCCESS);
                assert_eq!(WRITERS.take(), 0);
                fs::rename(saved, ledger)?;
                assert_eq!(request(), ExitCode::SUCCESS);
                assert_eq!(WRITERS.take(), 0);
                Ok(())
            },
            |[warm, resumed, selected]| {
                let resume: Value = serde_json::from_slice(resumed)?;
                let selection: Value = serde_json::from_slice(warm)?;
                assert_eq!(selection["status"], "selected");
                assert_eq!(resume["status"], "resume");
                assert_eq!(resume["ticket"], selection["ticket"]["id"]);
                assert_eq!(selected, warm);
                Ok(())
            },
        )
    }

    fn rule_digest(store: &Connection, names: &Path) -> rusqlite::Result<Vec<u8>> {
        store.query_row(
            "SELECT digest FROM observed_input WHERE kind='local_rule' AND path=?1",
            [names.as_os_str().as_encoded_bytes()],
            |row| row.get::<_, Vec<u8>>(0),
        )
    }

    #[test]
    fn next_repairs_late_observation_saves() -> TestResult {
        observations::<4>(
            Fixture::State,
            |state, unit, request| {
                let store = open_store(state)?;
                assert_eq!(request(), ExitCode::SUCCESS);
                let repo = env::current_dir()?.join("repo");
                let names = repo.join("docs/style/names.md");
                let digest = || rule_digest(&store, &names);
                let text = fs::read_to_string(&names)?;
                let original = digest()?;
                fs::write(&names, format!("{text}\nEarlier rule\n"))?;
                File::open(&names)?.set_modified(SystemTime::UNIX_EPOCH)?;
                let mut source = FindingSource::open(&repo)?;
                source.start_observations(unit);
                let _ =
                    crate::sites::Catalog::observed(&repo, &mut source.observations.borrow_mut())?;
                let staged = source
                    .observations
                    .borrow()
                    .changed
                    .iter()
                    .find(|(key, _)| key.path == names.as_os_str().as_encoded_bytes())
                    .ok_or("missing earlier rule")?
                    .1
                    .digest
                    .clone();
                assert_ne!(staged, original);
                let current = source.read_ledger(Path::new("ledger.sqlite"), |_, connection| {
                    let _ = crate::ledger_read::LedgerRevision::read(connection)?;
                    fs::write(&names, &text)?;
                    File::open(&names)?
                        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1))?;
                    assert_eq!(request(), ExitCode::SUCCESS);
                    Ok::<_, Box<dyn Error>>(digest()?)
                })?;
                assert_ne!(current, staged);
                assert_eq!(digest()?, staged);
                let _ = LOADS.take();
                assert_eq!(request(), ExitCode::SUCCESS);
                assert!(LOADS.take().iter().any(|kind| kind == "local_rule"));
                assert_eq!(digest()?, current);
                fresh_selection(&store, request)
            },
            |[_, first, second, fresh]| {
                same_replies([fresh, first, second]);
                Ok(())
            },
        )
    }

    #[test]
    fn next_recovers_from_interrupted_observation_saves() -> TestResult {
        observations(
            Fixture::State,
            |state, _, request| {
                let store = open_store(state)?;
                assert_eq!(request(), ExitCode::SUCCESS);
                let names = env::current_dir()?.join("repo/docs/style/names.md");
                let digest = || rule_digest(&store, &names);
                let current = digest()?;
                // Abort the second update. The first update must also disappear.
                let count = store.execute("UPDATE observed_input SET program_version='old'", [])?;
                assert!(count > 1);
                store.execute_batch(
                    "CREATE TRIGGER interrupt_save AFTER UPDATE ON observed_input
             WHEN (SELECT count(*) FROM observed_input WHERE program_version != 'old') = 2
             BEGIN SELECT RAISE(ABORT, 'interrupted save'); END;",
                )?;
                let check_versions = |version: &str| -> TestResult {
                    let (rows, matching): (i64, i64) = store.query_row(
                        "SELECT count(*), sum(program_version=?1) FROM observed_input",
                        [version],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    assert_eq!(rows, i64::try_from(count)?);
                    assert_eq!(matching, rows);
                    Ok(())
                };
                let saves = SAVES.get();
                let _ = super::SAVE_ERROR.take();
                assert_eq!(request(), ExitCode::SUCCESS);
                assert_eq!(SAVES.get(), saves + 1);
                assert_eq!(
                    super::SAVE_ERROR.take().as_deref(),
                    Some("interrupted save")
                );
                check_versions("old")?;
                store.execute_batch("DROP TRIGGER interrupt_save")?;
                let _ = LOADS.take();
                assert_eq!(request(), ExitCode::SUCCESS);
                assert!(LOADS.take().iter().any(|kind| kind == "local_rule"));
                assert_eq!(digest()?, current);
                check_versions(env!("CARGO_STYLE_PROGRAM_VERSION"))?;
                Ok(())
            },
            |replies| {
                same_replies(replies);
                Ok(())
            },
        )
    }

    #[test]
    fn next_tracks_missing_proposals() -> TestResult {
        observations::<3>(
            Fixture::State,
            |state, _, request| {
                let store = open_store(state)?;
                assert_eq!(request(), ExitCode::SUCCESS);
                let mut state: Value = serde_json::from_slice(&fs::read("state.json")?)?;
                let fields = state.as_object_mut().ok_or("expected state object")?;
                let _ = fields.remove("proposals_folder");
                let _ = fields.remove("proposals");
                fs::write("state.json", serde_json::to_vec(&state)?)?;
                let ledger = Path::new("ledger.sqlite");
                let stamp = |path: &Path| {
                    store.query_row(
                        "SELECT (SELECT stamp FROM observed_input WHERE kind='decision' AND path=?1)",
                        [path.as_os_str().as_encoded_bytes()],
                        |row| row.get::<_, Option<Vec<u8>>>(0),
                    )
                };
                let first = env::current_dir()?.join("missing-one.md");
                let second = first.with_file_name("missing-two.md");
                for path in [&first, &second] {
                    assert_eq!(
                        fixture_writer(ledger)?.execute(
                            "UPDATE held_findings SET proposal=?1 WHERE state='filed'",
                            [path.to_str().ok_or("invalid proposal path")?],
                        )?,
                        1
                    );
                    let held = HELD_CHECKS.get();
                    assert_eq!(request(), ExitCode::SUCCESS);
                    assert!(HELD_CHECKS.get() > held);
                    assert_eq!(stamp(path)?.as_deref(), Some(b"absent".as_slice()));
                }
                assert_eq!(stamp(&first)?, None);
                Ok(())
            },
            |[_, first, second]| {
                for reply in [first, second] {
                    let selection: Value = serde_json::from_slice(reply)?;
                    assert!(selection["status"].is_string());
                }
                Ok(())
            },
        )
    }

    struct Changes<'a> {
        store:   Connection,
        request: &'a dyn Fn() -> ExitCode,
        time:    SystemTime,
    }

    impl Changes<'_> {
        fn positive(&self, path: &Path) -> TestResult {
            let stamp: Vec<u8> = self.store.query_row(
                "SELECT stamp FROM observed_input WHERE path=?1",
                [path.as_os_str().as_encoded_bytes()],
                |row| row.get(0),
            )?;
            let (resolved, _): (Vec<u8>, Value) = serde_json::from_slice(&stamp)?;
            assert_eq!(
                resolved,
                path.canonicalize()?.as_os_str().as_encoded_bytes()
            );
            Ok(())
        }

        fn select(&self) {
            assert_eq!((self.request)(), ExitCode::SUCCESS);
        }

        fn changed(&mut self, path: &Path) -> TestResult {
            self.time += Duration::from_secs(10);
            File::open(path)?.set_modified(self.time)?;
            self.select();
            Ok(())
        }

        fn fresh(&self) -> TestResult { fresh_selection(&self.store, self.request) }

        fn compare(&mut self, path: &Path) -> TestResult {
            self.changed(path)?;
            self.fresh()
        }

        fn unchanged_twice(&self) {
            let _ = WRITERS.take();
            for _ in 0..2 {
                self.select();
                assert_eq!(WRITERS.take(), 0);
            }
        }
    }

    fn changes<const N: usize>(
        fixture: Fixture,
        check: impl FnOnce([&[u8]; N]),
        run: impl FnOnce(&Path, &mut Changes<'_>) -> TestResult,
    ) -> TestResult {
        observations(
            fixture,
            |state, _, request| {
                let mut changes = Changes {
                    store: open_store(state)?,
                    request,
                    time: SystemTime::UNIX_EPOCH,
                };
                run(&env::current_dir()?, &mut changes)
            },
            |replies| {
                check(replies);
                Ok(())
            },
        )
    }

    fn one_change([_, stored, fresh]: [&[u8]; 3]) {
        assert_eq!(stored, fresh);
    }

    fn two_changes([_, first, fresh_first, second, fresh_second]: [&[u8]; 5]) {
        assert_eq!(first, fresh_first);
        assert_eq!(second, fresh_second);
    }

    fn supply_proposals() -> TestResult {
        let mut state: Value = serde_json::from_slice(&fs::read("state.json")?)?;
        state["proposals"] = serde_json::json!({});
        fs::write("state.json", serde_json::to_vec(&state)?)?;
        Ok(())
    }

    fn add_member(member: &Path) -> TestResult {
        fs::create_dir_all(member)?;
        let rule = "---\ntier: E\n---\n# Member rule\n";
        fs::write(member.join("member.md"), rule)?;
        Ok(())
    }

    const EXTRA: &str = "---\ntier: E\n---\n# Extra rule\n";
    const REDIRECT_RULE: &str = "---\ntier: E\n---\n# Redirect\n";

    fn edit_rule(names: &Path) -> io::Result<()> {
        let original = fs::read_to_string(names)?;
        assert!(original.contains("fixture"));
        fs::write(names, original.replace("fixture", "updated"))
    }

    #[test]
    fn next_observes_rule_edits_and_additions() -> TestResult {
        changes(Fixture::State, two_changes, |directory, scan| {
            let rules = directory.join("repo/docs/style");
            scan.select();
            let names = rules.join("names.md");
            scan.positive(&names)?;
            edit_rule(&names)?;
            scan.compare(&names)?;
            scan.positive(&rules)?;
            fs::write(rules.join("extra.md"), EXTRA)?;
            scan.compare(&rules)
        })
    }

    fn member_inputs(docs: &Path) -> TestResult {
        edit_rule(&docs.join("style/names.md"))?;
        fs::write(docs.join("style/extra.md"), EXTRA)?;
        Ok(())
    }

    #[test]
    fn next_ignores_changes_in_the_checkout_git_folder() -> TestResult {
        changes(Fixture::State, same_replies, |directory, scan| {
            let repo = directory.join("repo");
            add_member(&repo.join("docs/alpha/style"))?;
            let git = repo.join(".git");
            let scratch = git.join("scratch");
            fs::create_dir(&scratch)?;
            scan.select();
            fs::write(scratch.join("new"), "")?;
            scan.unchanged_twice();

            let unit = env::var("CARGO_STYLE_TEST_OBSERVATION_ROOT")?;
            let rows = open_inputs(&repo, &unit).unused;
            let (_, workspace) = rows
                .iter()
                .find(|(key, _)| key.kind == "checkout_workspace")
                .ok_or("missing checkout workspace")?;
            assert_eq!(
                serde_json::from_slice::<Value>(&workspace.value)?,
                serde_json::json!([{"directory": "crates/alpha", "package": "alpha"}])
            );
            for key in rows.keys().filter(|key| key.kind == "folder") {
                let path = Path::new(OsStr::from_bytes(&key.path));
                assert!(!path.starts_with(&git), "{}", path.display());
            }
            Ok(())
        })
    }

    #[test]
    fn next_reuses_a_new_member_rule_without_writes() -> TestResult {
        changes::<5>(
            Fixture::State,
            |[_, stored, fresh, first, second]| {
                assert_eq!(stored, fresh);
                same_replies([fresh, first, second]);
            },
            |directory, scan| {
                let docs = directory.join("repo/docs");
                member_inputs(&docs)?;
                scan.select();
                scan.positive(&docs)?;
                add_member(&docs.join("alpha/style"))?;
                scan.compare(&docs)?;
                scan.unchanged_twice();
                Ok(())
            },
        )
    }

    #[test]
    fn next_reuses_a_new_member_rule_with_git_dir() -> TestResult {
        changes(Fixture::Git, same_replies, |directory, scan| {
            let docs = directory.join("repo/docs");
            member_inputs(&docs)?;
            add_member(&docs.join("alpha/style"))?;
            scan.select();
            scan.unchanged_twice();
            Ok(())
        })
    }

    fn catalog(directory: &Path) -> TestResult<Catalog> {
        let repo = directory.join("repo");
        let unit = env::var("CARGO_STYLE_TEST_OBSERVATION_ROOT")?;
        let mut inputs = open_inputs(&repo, &unit);
        Ok(crate::sites::Catalog::observed(&repo, &mut inputs)?)
    }

    fn redirect_rule(directory: &Path, scan: &mut Changes<'_>, supplied: bool) -> TestResult {
        let docs = directory.join("repo/docs");
        let rules = docs.join("style");
        let member = docs.join("alpha/style");
        let link = member.join("linked.md");
        let extra = rules.join("extra.md");
        member_inputs(&docs)?;
        add_member(&member)?;
        if supplied {
            symlink(&extra, &link)?;
        }
        scan.select();
        scan.positive(&member)?;
        scan.positive(&extra)?;
        if !supplied {
            symlink(&extra, &link)?;
            scan.compare(&member)?;
        }
        let shared = catalog(directory)?;
        let scopes: Vec<_> = shared
            .discoveries("local:docs/style/extra.md")
            .map(|rule| rule.catalog_entry()["directory"].clone())
            .collect();
        assert_eq!(
            scopes,
            [serde_json::Value::Null, serde_json::json!("crates/alpha")]
        );
        scan.positive(&extra)?;
        let target = docs.join("redirect.md");
        fs::write(&target, REDIRECT_RULE)?;
        fs::remove_file(&link)?;
        symlink(&target, &link)?;
        let original = fs::read("state.json")?;
        if supplied {
            supply_proposals()?;
        }
        scan.compare(&member)?;
        let catalog = catalog(directory)?;
        let redirected = catalog.rule("local:docs/redirect.md")?.catalog_entry();
        assert_eq!(redirected["directory"], "crates/alpha");
        scan.positive(&extra)?;
        if supplied {
            fs::remove_file(&extra)?;
            fs::write("state.json", original)?;
            scan.compare(&rules)?;
        }
        Ok(())
    }

    #[test]
    fn next_observes_rule_links_and_redirects_with_git_dir() -> TestResult {
        changes(Fixture::Git, two_changes, |directory, scan| {
            redirect_rule(directory, scan, false)
        })
    }

    #[test]
    fn next_observes_rule_redirects_with_supplied_proposals() -> TestResult {
        changes(Fixture::State, two_changes, |directory, scan| {
            redirect_rule(directory, scan, true)
        })
    }

    fn remove_rule(directory: &Path, scan: &mut Changes<'_>) -> TestResult {
        let docs = directory.join("repo/docs");
        let rules = docs.join("style");
        let member = docs.join("alpha/style");
        let extra = rules.join("extra.md");
        member_inputs(&docs)?;
        add_member(&member)?;
        let target = docs.join("redirect.md");
        fs::write(&target, REDIRECT_RULE)?;
        symlink(target, member.join("linked.md"))?;
        scan.select();
        scan.positive(&extra)?;
        fs::remove_file(&extra)?;
        File::open(&rules)?.set_modified(SystemTime::UNIX_EPOCH)?;
        scan.select();
        let remaining: bool = scan.store.query_row(
            "SELECT EXISTS(SELECT 1 FROM observed_input WHERE path=?1)",
            [extra.as_os_str().as_encoded_bytes()],
            |row| row.get(0),
        )?;
        assert!(!remaining);
        let remaining_rules = catalog(directory)?;
        assert!(remaining_rules.rule("local:docs/style/extra.md").is_err());
        scan.fresh()
    }

    #[test]
    fn next_observes_rule_removal_with_git_dir() -> TestResult {
        changes(Fixture::Git, one_change, remove_rule)
    }

    #[test]
    fn next_observes_rule_removal_and_restoration_with_supplied_proposals() -> TestResult {
        changes(Fixture::State, two_changes, |directory, scan| {
            supply_proposals()?;
            remove_rule(directory, scan)?;
            let rules = directory.join("repo/docs/style");
            let extra = rules.join("extra.md");
            fs::write(&extra, EXTRA)?;
            scan.compare(&rules)?;
            scan.positive(&extra)
        })
    }

    #[test]
    fn next_observes_workspace_changes() -> TestResult {
        changes(Fixture::State, two_changes, |directory, scan| {
            let repo = directory.join("repo");
            let docs = repo.join("docs");
            edit_rule(&docs.join("style/names.md"))?;
            add_member(&docs.join("alpha/style"))?;
            scan.select();
            let workspace = repo.join("Cargo.toml");
            scan.positive(&workspace)?;
            scan.positive(&docs)?;
            let beta = repo.join("crates/beta");
            fs::create_dir(&beta)?;
            let package = "[package]\nname='beta'\nversion='1.0.0'\n";
            fs::write(beta.join("Cargo.toml"), package)?;
            let members = "[workspace]\nmembers=['crates/alpha','crates/beta']\n";
            fs::write(&workspace, members)?;
            File::open(repo.join("crates"))?.set_modified(SystemTime::UNIX_EPOCH)?;
            File::open(&workspace)?.set_modified(SystemTime::UNIX_EPOCH)?;
            let beta_rules = docs.join("beta/style");
            fs::create_dir_all(&beta_rules)?;
            fs::write(beta_rules.join("beta.md"), "---\ntier: E\n---\n# Beta\n")?;
            scan.compare(&docs)?;
            let catalog = catalog(directory)?;
            let rule = catalog.rule("local:docs/beta/style/beta.md")?;
            assert_eq!(rule.catalog_entry()["directory"], "crates/beta");
            let manifest = directory.join("repo/crates/alpha/Cargo.toml");
            scan.positive(&manifest)?;
            let edited = fs::read_to_string(&manifest)? + "\n# New manifest\n";
            fs::write(&manifest, &edited)?;
            scan.changed(&manifest)?;
            let value: Vec<u8> = scan.store.query_row(
                "SELECT value FROM observed_input WHERE kind='manifest' AND path=?1",
                [manifest.as_os_str().as_encoded_bytes()],
                |row| row.get(0),
            )?;
            let saved: Vec<u8> = serde_json::from_slice(&value)?;
            assert_eq!(saved, edited.as_bytes());
            scan.fresh()
        })
    }

    fn decision_inputs(directory: &Path) -> TestResult<PathBuf> {
        // The decision still names the original rule blob.
        edit_rule(&directory.join("repo/docs/style/names.md"))?;
        Ok(directory.join("former-proposals"))
    }

    #[test]
    fn next_observes_decision_edits_and_replacements() -> TestResult {
        changes(Fixture::State, two_changes, |directory, scan| {
            let folder = decision_inputs(directory)?;
            let decision = folder.join("decision.md");
            let text = fs::read_to_string(&decision)?;
            assert!(text.contains("status: open"));
            scan.select();
            scan.positive(&decision)?;
            fs::write(&decision, text.replace("status: open", "status: shut"))?;
            scan.compare(&decision)?;
            scan.positive(&decision)?;
            let replacement = directory.join("replacement");
            fs::write(&replacement, &text)?;
            fs::rename(&replacement, &decision)?;
            scan.compare(&folder)
        })
    }

    #[test]
    fn next_observes_decision_creation() -> TestResult {
        changes(Fixture::State, two_changes, |directory, scan| {
            let folder = decision_inputs(directory)?;
            let text = fs::read(folder.join("decision.md"))?;
            let added = folder.join("added.md");
            scan.select();
            scan.positive(&folder)?;
            fs::write(&added, "ordinary text")?;
            scan.compare(&folder)?;
            scan.positive(&added)?;
            fs::write(&added, text)?;
            scan.compare(&added)
        })
    }

    #[test]
    fn next_observes_decision_archives() -> TestResult {
        changes(Fixture::State, two_changes, |directory, scan| {
            let folder = decision_inputs(directory)?;
            let added = folder.join("added.md");
            let _ = fs::copy(folder.join("decision.md"), &added)?;
            scan.select();
            scan.positive(&added)?;
            let nested = folder.join("archive/2026/12");
            fs::create_dir_all(&nested)?;
            let moved = nested.join("moved.md");
            fs::rename(&added, &moved)?;
            File::open(&nested)?.set_modified(SystemTime::UNIX_EPOCH)?;
            scan.compare(&folder)?;
            scan.positive(&moved)?;
            fs::remove_file(&moved)?;
            scan.compare(&nested)
        })
    }

    #[test]
    fn next_observes_decision_links_and_target_edits() -> TestResult {
        changes(Fixture::State, two_changes, |directory, scan| {
            let folder = decision_inputs(directory)?;
            let added = folder.join("added.md");
            let target = directory.join("target");
            scan.select();
            scan.positive(&folder)?;
            fs::write(&target, "before")?;
            symlink(&target, &added)?;
            scan.compare(&folder)?;
            scan.positive(&added)?;
            fs::write(&target, "after!")?;
            scan.compare(&target)
        })
    }

    #[test]
    fn next_observes_decision_link_permissions() -> TestResult {
        changes(Fixture::State, one_change, |directory, scan| {
            let folder = decision_inputs(directory)?;
            let added = folder.join("added.md");
            let target = directory.join("target");
            fs::write(&target, "after!")?;
            symlink(&target, &added)?;
            scan.select();
            scan.positive(&added)?;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o0))?;
            let error = File::open(&target)
                .err()
                .ok_or("target is still readable")?;
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            scan.compare(&folder)
        })
    }

    fn registration_changes(directory: &Path, scan: &mut Changes<'_>) -> TestResult {
        let folder = decision_inputs(directory)?;
        scan.select();
        let registry = directory.join("showrunners/review-folders");
        let registration = fs::read_dir(registry)?
            .next()
            .ok_or("missing owner")??
            .path()
            .join("proposal.json");
        scan.positive(&registration)?;
        fs::write(&registration, "[]")?;
        scan.compare(&registration)?;
        let root = directory.parent().ok_or("no fixture root")?;
        let production = root.join("production.md");
        scan.positive(&production)?;
        let proposals = format!("- **Proposals:** `{}`", folder.display());
        fs::write(&production, proposals)?;
        scan.compare(&production)
    }

    #[test]
    fn next_observes_registration_and_production_changes_with_git_dir() -> TestResult {
        changes(Fixture::Git, two_changes, registration_changes)
    }

    #[test]
    fn next_observes_registration_and_production_changes_with_local_state() -> TestResult {
        changes(Fixture::State, two_changes, registration_changes)
    }
}
