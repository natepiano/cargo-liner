//! Resolve paths that start with a home directory marker.

use std::io;
use std::io::Error;
use std::path::Component;
use std::path::MAIN_SEPARATOR_STR;
use std::path::Path;
use std::path::PathBuf;
use std::str;
use std::str::Utf8Error;

use nix::unistd::User;

use crate::outside_reads;

pub(crate) enum HomePathError {
    MissingHome(Error),
    InvalidUser(Utf8Error),
    UnknownUser,
    UserLookup,
}

pub(crate) fn expand(path: &Path) -> Result<PathBuf, HomePathError> {
    let mut components = path.components();
    let first = match components.next() {
        Some(Component::CurDir) => components.next(),
        first => first,
    };
    let Some(Component::Normal(first)) = first else {
        return Ok(path.to_owned());
    };
    let Some(user) = first.as_encoded_bytes().strip_prefix(b"~") else {
        return Ok(path.to_owned());
    };
    let home = if user.is_empty() {
        directory().map_err(HomePathError::MissingHome)?
    } else {
        let name = str::from_utf8(user).map_err(HomePathError::InvalidUser)?;
        User::from_name(name)
            .map_err(|_| HomePathError::UserLookup)?
            .ok_or(HomePathError::UnknownUser)?
            .dir
    };
    Ok(home.join(components.as_path()))
}

pub(crate) fn directory() -> io::Result<PathBuf> {
    match outside_reads::var_os("HOME") {
        Some(home) if home.is_empty() => Ok(PathBuf::from(MAIN_SEPARATOR_STR)),
        Some(home) => Ok(home.into()),
        None => dirs::home_dir().ok_or_else(|| io::Error::other("cannot find the home directory")),
    }
}
