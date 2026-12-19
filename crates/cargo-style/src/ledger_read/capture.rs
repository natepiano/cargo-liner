//! Keep private WAL copies in the build folder for the style unit.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::fs::DirEntry;
use std::fs::File;
use std::fs::TryLockError;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use tempfile::TempDir;

use super::constants::BUILD_CONFIG;
use super::constants::BUILD_ROOT;
use super::constants::CAPTURE_FOLDER;
use super::constants::EXCLUDED_ROOTS;
use super::constants::SNAPSHOT_PREFIX;
use super::constants::TEMP_DIRECTORY_VARIABLE;
use crate::machine_config;
use crate::outside_reads;

pub(super) struct Capture {
    directory: TempDir,
    _lock:     File,
}

impl Capture {
    pub(super) fn create(repository: &OsStr) -> io::Result<Self> {
        let directory = machine_config::config_directory()
            .map_err(|error| at_path(Path::new(BUILD_CONFIG), &error))?;
        Self::create_in(repository, &directory, &env::temp_dir())
    }

    pub(super) fn create_in(
        repository: &OsStr,
        config_directory: &Path,
        temporary: &Path,
    ) -> io::Result<Self> {
        let config = config_directory.join(BUILD_CONFIG);
        let text =
            outside_reads::read_to_string(&config).map_err(|error| at_path(&config, &error))?;
        let host = machine_config::short_host_name().map_err(|error| at_path(&config, &error))?;
        let root = build_root(&text, &host, temporary).map_err(|error| at_path(&config, &error))?;
        let folder = capture_folder(root, repository)?;
        // Hold the folder lock until the new directory has its own lock.
        let _guard = lock_directory(&folder)?;
        for entry in fs::read_dir(&folder).map_err(|error| at_path(&folder, &error))? {
            let entry = entry.map_err(|error| at_path(&folder, &error))?;
            if entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(SNAPSHOT_PREFIX.as_bytes())
            {
                match remove_stale(&entry) {
                    Err(error) if error.kind() == ErrorKind::NotFound => {},
                    result => result.map_err(|error| at_path(&entry.path(), &error))?,
                }
            }
        }
        let directory = tempfile::Builder::new()
            .prefix(SNAPSHOT_PREFIX)
            .tempdir_in(&folder)
            .map_err(|error| at_path(&folder, &error))?;
        let lock = lock_directory(directory.path())?;
        Ok(Self {
            directory,
            _lock: lock,
        })
    }

    pub(super) fn path(&self) -> &Path { self.directory.path() }
}

fn at_path(path: &Path, error: &Error) -> Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn build_root(text: &str, host: &str, temporary: &Path) -> io::Result<PathBuf> {
    let settings = machine_config::machine_settings(text);
    let setting = |key: &str| {
        machine_config::effective_setting(&settings, key, host).filter(|value| !value.is_empty())
    };
    let expand = |value: &str| {
        let path = value.replace(TEMP_DIRECTORY_VARIABLE, &temporary.to_string_lossy());
        machine_config::expand_home(Path::new(&path))
            .map_err(|error| at_path(Path::new(&path), &error))
    };
    let root = expand(
        setting(BUILD_ROOT)
            .ok_or_else(|| io::Error::other("missing roots.build in build_folders.conf"))?,
    )?;
    if !root.is_absolute() {
        return Err(io::Error::other(format!(
            "roots.build must be absolute: {}",
            root.display()
        )));
    }
    let resolved = root
        .canonicalize()
        .map_err(|error| at_path(&root, &error))?;
    let configured = EXCLUDED_ROOTS.into_iter().filter_map(setting).map(expand);
    for excluded in std::iter::once(Ok(temporary.to_owned())).chain(configured) {
        let excluded = excluded?;
        if root.starts_with(&excluded)
            || resolved.starts_with(&excluded)
            || excluded
                .canonicalize()
                .is_ok_and(|path| resolved.starts_with(path))
        {
            return Err(io::Error::other(format!(
                "unsafe build root {}",
                root.display()
            )));
        }
    }
    Ok(resolved)
}

fn capture_folder(mut folder: PathBuf, repository: &OsStr) -> io::Result<PathBuf> {
    let mut unit = repository.to_owned();
    unit.push("-style");
    for component in [
        Path::new(repository),
        Path::new(&unit),
        Path::new(CAPTURE_FOLDER),
    ] {
        folder.push(component);
        match fs::create_dir(&folder) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                if !folder
                    .symlink_metadata()
                    .map_err(|error| at_path(&folder, &error))?
                    .is_dir()
                {
                    return Err(io::Error::other(format!(
                        "invalid build folder {}",
                        folder.display()
                    )));
                }
            },
            result => result.map_err(|error| at_path(&folder, &error))?,
        }
    }
    Ok(folder)
}

fn lock_directory(path: &Path) -> io::Result<File> {
    let directory = File::open(path).map_err(|error| at_path(path, &error))?;
    directory.lock().map_err(|error| at_path(path, &error))?;
    Ok(directory)
}

fn remove_stale(entry: &DirEntry) -> io::Result<()> {
    if !entry.file_type()?.is_dir() {
        return Ok(());
    }
    let directory = File::open(entry.path())?;
    match directory.try_lock() {
        Ok(()) => fs::remove_dir_all(entry.path()),
        Err(TryLockError::WouldBlock) => Ok(()),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;

    use super::build_root;

    #[test]
    fn home_build_root_is_valid_but_temporary_roots_are_not() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let home = fixture.path().join("home");
        let temporary = fixture.path().join("temp");
        let build = home.join("build");
        let unsafe_build = temporary.join("build");
        fs::create_dir_all(&build)?;
        fs::create_dir_all(&unsafe_build)?;
        let settings = format!(
            "roots.build={}\nroots.build.other={}\nroots.session={}/session\nroots.session.blocked={}",
            build.display(),
            unsafe_build.display(),
            home.display(),
            home.display()
        );
        assert_eq!(
            build_root(&settings, "mac", &temporary)?,
            build.canonicalize()?
        );
        assert!(build_root(&settings, "other", &temporary).is_err());
        assert!(build_root(&settings, "blocked", &temporary).is_err());
        Ok(())
    }
}
