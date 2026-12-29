use std::fs;
use std::fs::DirBuilder;
use std::fs::OpenOptions;
use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use crate::constants::NEW;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::constants::TMP;
use crate::identity::MessageId;
use crate::outcome;

pub(crate) fn folder(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(PRIVATE_FOLDER_MODE);
    outcome::at("create", path, builder.create(path))
}

pub(super) fn move_file(source: &Path, destination: &Path) -> io::Result<()> {
    let operation = format!("rename {} to", source.display());
    let result = destination.try_exists().and_then(|exists| {
        if exists {
            return Err(ErrorKind::AlreadyExists.into());
        }
        fs::rename(source, destination)
    });
    outcome::at(&operation, destination, result)
}

pub(super) fn publish(root: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let part = root.join(TMP).join(MessageId::new().to_string());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut file = outcome::at("create", &part, options.open(&part))?;
    outcome::at("write", &part, file.write_all(bytes))?;
    move_file(&part, &root.join(NEW).join(name))
}
