//! Read a SQLite database without creating sidecars beside it.

use std::fs;
use std::fs::Metadata;
use std::io;
use std::io::ErrorKind;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

use rusqlite::Connection;
use rusqlite::Error as SqliteError;
use rusqlite::OpenFlags;
use rusqlite::ffi;
use url::Url;

const WAL_SUFFIX: &str = "-wal";

#[derive(PartialEq, Eq)]
pub(crate) struct DatabaseFiles {
    main:     FileVersion,
    wal:      WalFile,
    shared:   bool,
    rollback: bool,
}

#[derive(PartialEq, Eq)]
enum WalFile {
    Absent,
    Present(FileVersion, Option<[u8; 32]>),
}

#[derive(PartialEq, Eq)]
struct FileVersion {
    device:   u64,
    inode:    u64,
    length:   u64,
    modified: (i64, i64),
    changed:  (i64, i64),
}

impl From<Metadata> for FileVersion {
    fn from(file: Metadata) -> Self {
        Self {
            device:   file.dev(),
            inode:    file.ino(),
            length:   file.len(),
            modified: (file.mtime(), file.mtime_nsec()),
            changed:  (file.ctime(), file.ctime_nsec()),
        }
    }
}

impl DatabaseFiles {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let main = fs::metadata(path)?.into();
        let wal = match fs::File::open(sidecar(path, WAL_SUFFIX)) {
            Ok(mut file) => {
                let version = file.metadata()?.into();
                // The WAL header includes the checkpoint sequence and both salts.
                let mut header = [0; 32];
                let generation = match file.read_exact(&mut header) {
                    Ok(()) => Some(header),
                    Err(error) if error.kind() == ErrorKind::UnexpectedEof => None,
                    Err(error) => return Err(error),
                };
                WalFile::Present(version, generation)
            },
            Err(error) if error.kind() == ErrorKind::NotFound => WalFile::Absent,
            Err(error) => return Err(error),
        };
        Ok(Self {
            main,
            wal,
            shared: sidecar(path, "-shm").try_exists()?,
            rollback: sidecar(path, "-journal").try_exists()?,
        })
    }

    /// SQLite ignores incomplete frames in the private WAL. A restart changes the header.
    pub(crate) fn snapshot_valid(&self, current: &Self) -> bool {
        if self.main != current.main
            || self.shared != current.shared
            || self.rollback != current.rollback
        {
            return false;
        }
        match (&self.wal, &current.wal) {
            (WalFile::Present(old, Some(before)), WalFile::Present(new, Some(after))) => {
                old.device == new.device
                    && old.inode == new.inode
                    && old.length <= new.length
                    && before == after
            },
            _ => self.wal == current.wal,
        }
    }

    pub(crate) const fn is_quiet(&self) -> bool { !self.uses_wal() && !self.rollback }

    pub(crate) const fn uses_wal(&self) -> bool {
        !matches!(self.wal, WalFile::Absent) || self.shared
    }

    pub(crate) const fn has_rollback(&self) -> bool { self.rollback }

    /// Let SQLite build its WAL index in the private directory.
    pub(crate) fn copy_wal_database(&self, path: &Path, copy: &Path) -> io::Result<()> {
        let _ = fs::copy(path, copy)?;
        self.copy_wal(path, copy)
    }

    pub(crate) fn copy_wal(&self, path: &Path, copy: &Path) -> io::Result<()> {
        if matches!(self.wal, WalFile::Present(..)) {
            let _ = fs::copy(sidecar(path, WAL_SUFFIX), sidecar(copy, WAL_SUFFIX))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DatabaseReadMode<'a> {
    Locked,
    Immutable,
    PrivateWal(&'a Path),
}

pub(crate) fn open_read_only(
    path: &Path,
    mode: DatabaseReadMode<'_>,
) -> Result<Connection, SqliteError> {
    let mut uri =
        Url::from_file_path(path).map_err(|()| SqliteError::InvalidPath(path.to_owned()))?;
    match mode {
        DatabaseReadMode::PrivateWal(main) => {
            register_wal_vfs()?;
            // SQLite treats a plus sign literally. Encode spaces as %20.
            let source: String =
                url::form_urlencoded::byte_serialize(main.as_os_str().as_encoded_bytes()).collect();
            uri.set_query(Some(&format!(
                "mode=ro&vfs=style-wal&source={}",
                source.replace('+', "%20")
            )));
        },
        DatabaseReadMode::Locked => uri.set_query(Some("mode=ro")),
        DatabaseReadMode::Immutable => uri.set_query(Some("mode=ro&immutable=1")),
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    Connection::open_with_flags(uri.as_str(), flags)
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// SQLite derives sidecar names from the private path. Redirect only the main file.
#[allow(
    unsafe_code,
    reason = "SQLite exposes VFS registration through its C API"
)]
fn register_wal_vfs() -> Result<(), SqliteError> {
    static REGISTERED: OnceLock<i32> = OnceLock::new();
    // SAFETY: SQLite owns unix-none for the process lifetime. The copy keeps its
    // file layout and methods. SQLite retains the new VFS pointer after registration.
    let code = *REGISTERED.get_or_init(|| unsafe {
        let base = ffi::sqlite3_vfs_find(c"unix-none".as_ptr());
        if base.is_null() {
            return ffi::SQLITE_CANTOPEN;
        }
        let vfs = Box::new(ffi::sqlite3_vfs {
            zName: c"style-wal".as_ptr(),
            pNext: std::ptr::null_mut(),
            xOpen: Some(open_wal_file),
            ..*base
        });
        ffi::sqlite3_vfs_register(Box::into_raw(vfs), 0)
    });
    if code == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(SqliteError::SqliteFailure(ffi::Error::new(code), None))
    }
}

#[allow(unsafe_code, reason = "SQLite calls xOpen through the VFS ABI")]
unsafe extern "C" fn open_wal_file(
    _vfs: *mut ffi::sqlite3_vfs,
    name: ffi::sqlite3_filename,
    file: *mut ffi::sqlite3_file,
    flags: std::ffi::c_int,
    output: *mut std::ffi::c_int,
) -> std::ffi::c_int {
    // SAFETY: SQLite supplies the file buffer and keeps the URI and its parameter
    // strings alive until xClose. Only a main database has a source parameter.
    unsafe {
        let base = ffi::sqlite3_vfs_find(c"unix-none".as_ptr());
        if base.is_null() {
            return ffi::SQLITE_CANTOPEN;
        }
        let Some(open) = (*base).xOpen else {
            return ffi::SQLITE_CANTOPEN;
        };
        let path = if flags & ffi::SQLITE_OPEN_MAIN_DB != 0 {
            if flags & ffi::SQLITE_OPEN_READONLY == 0 || flags & ffi::SQLITE_OPEN_URI == 0 {
                return ffi::SQLITE_CANTOPEN;
            }
            let source = ffi::sqlite3_uri_parameter(name, c"source".as_ptr());
            if source.is_null() {
                return ffi::SQLITE_CANTOPEN;
            }
            source
        } else {
            name
        };
        open(base, path, file, flags, output)
    }
}
