//! Read settings for the local host.

use std::collections::HashMap;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use nix::unistd::gethostname;

use crate::home_path;
use crate::home_path::HomePathError;
use crate::outside_reads;

pub(crate) fn config_directory() -> io::Result<PathBuf> {
    match outside_reads::var_os("CONF_DIR").filter(|value| !value.is_empty()) {
        Some(path) => expand_home(Path::new(&path)),
        None => Ok(home_path::directory()?.join(".claude/config")),
    }
}

pub(crate) fn short_host_name() -> io::Result<String> {
    let name = gethostname()?;
    let invalid = |error| io::Error::new(ErrorKind::InvalidData, error);
    let name = name
        .to_str()
        .ok_or_else(|| invalid("the host name is not UTF-8"))?;
    let short = name
        .split('.')
        .next()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("the short host name is empty"))?;
    Ok(short.to_owned())
}

pub(crate) fn effective_setting<'a>(
    settings: &HashMap<&str, &'a str>,
    key: &str,
    host: &str,
) -> Option<&'a str> {
    settings
        .get(format!("{key}.{host}").as_str())
        .or_else(|| settings.get(key))
        .copied()
}

pub(crate) fn machine_settings(text: &str) -> HashMap<&str, &str> {
    let mut settings = HashMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with(['#', '[']) {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let value = value.trim();
            let end = value
                .char_indices()
                .find_map(|(index, character)| {
                    (character == '#'
                        && (index == 0 || value[..index].ends_with(char::is_whitespace)))
                    .then_some(index)
                })
                .unwrap_or(value.len());
            settings
                .entry(key.trim())
                .or_insert_with(|| value[..end].trim_end());
        }
    }
    settings
}

pub(crate) fn expand_home(path: &Path) -> io::Result<PathBuf> {
    match home_path::expand(path) {
        Ok(path) => Ok(path),
        Err(HomePathError::UnknownUser | HomePathError::InvalidUser(_)) => Ok(path.to_owned()),
        Err(HomePathError::MissingHome(_) | HomePathError::UserLookup) => {
            Err(io::Error::other("cannot expand the home directory"))
        },
    }
}
