use std::fs;
use std::fs::DirEntry;
use std::io;
use std::io::ErrorKind;
use std::path::Path;

use jiff::civil::Date;

use super::MailName;
use crate::outcome;

pub(crate) fn entries(path: &Path) -> io::Result<impl Iterator<Item = io::Result<DirEntry>> + '_> {
    let entries = match outcome::at_folder("list", path, fs::read_dir(path)) {
        Ok(list) => Some(list),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok(entries
        .into_iter()
        .flatten()
        .map(move |entry| outcome::at_folder("list", path, entry)))
}

pub(crate) fn archive_date(entry: &DirEntry) -> Option<Date> {
    let name = entry.file_name();
    let text = name.to_str()?;
    text.parse::<Date>()
        .ok()
        .filter(|date| date.to_string() == text)
}

pub(crate) fn files(
    path: &Path,
) -> io::Result<impl Iterator<Item = io::Result<(MailName, DirEntry)>> + '_> {
    Ok(entries(path)?.filter_map(|item| match item {
        Ok(entry) => Some(Ok((
            MailName::try_from(entry.file_name().to_str()?).ok()?,
            entry,
        ))),
        Err(error) => Some(Err(error)),
    }))
}

pub(super) fn archives(
    path: &Path,
    include: impl Fn(Date) -> bool,
) -> io::Result<impl Iterator<Item = io::Result<(Date, DirEntry)>>> {
    Ok(entries(path)?.filter_map(move |item| {
        let entry = match item {
            Ok(entry) => entry,
            Err(error) => return Some(Err(error)),
        };
        let date = archive_date(&entry)?;
        if !include(date) {
            return None;
        }
        match outcome::at("inspect", &entry.path(), entry.file_type()) {
            Ok(kind) => kind.is_dir().then_some(Ok((date, entry))),
            Err(error) => Some(Err(error)),
        }
    }))
}
