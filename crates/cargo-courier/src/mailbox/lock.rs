use std::fs::File;
use std::io;
use std::path::Path;

use rustix::fs;
use rustix::fs::Mode;
use rustix::fs::OFlags;

use crate::outcome;

#[derive(Clone, Copy)]
pub(crate) enum LockMode {
    Create,
    Existing,
}

pub(crate) fn lock(path: &Path, mode: LockMode) -> io::Result<File> {
    let mut flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    if matches!(mode, LockMode::Create) {
        flags |= OFlags::CREATE;
    }
    let fd = fs::open(path, flags, Mode::RUSR | Mode::WUSR);
    let file = File::from(outcome::at("open", path, fd.map_err(Into::into))?);
    if !outcome::at("inspect", path, file.metadata())?.is_file() {
        let reason = io::Error::other("expected a regular lock file");
        return outcome::at("lock", path, Err(reason));
    }
    outcome::at("lock", path, file.lock())?;
    Ok(file)
}
