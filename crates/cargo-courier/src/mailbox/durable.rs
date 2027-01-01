use std::fs;
use std::fs::DirBuilder;
use std::fs::OpenOptions;
use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use crate::constants::PRIVATE_FOLDER_MODE;
use crate::constants::TMP;
use crate::identity::MessageId;
use crate::outcome;

pub(crate) fn folder(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(PRIVATE_FOLDER_MODE);
    outcome::at_folder("create", path, builder.create(path))
}

pub(super) fn move_file(source: &Path, destination: &Path) -> io::Result<()> {
    let result = destination.try_exists().and_then(|exists| {
        if exists {
            return Err(ErrorKind::AlreadyExists.into());
        }
        fs::rename(source, destination)
    });
    result.map_err(|error| outcome::rename_error(source, destination, error))
}

pub(super) fn publish(root: &Path, destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let part = root.join(TMP).join(MessageId::new().to_string());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut file = outcome::at("create", &part, options.open(&part))?;
    outcome::at("write", &part, file.write_all(bytes))?;
    move_file(&part, destination)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::io::ErrorKind;

    use tempfile::TempDir;

    use crate::mailbox::durable;
    use crate::outcome::Problem;

    #[test]
    fn a_rename_error_omits_both_paths_from_the_phone_reason() -> io::Result<()> {
        let folder = TempDir::new()?;
        let source = folder.path().join("source");
        let destination = folder.path().join("destination");
        fs::write(&destination, "existing")?;
        let Err(error) = durable::move_file(&source, &destination) else {
            return Err(io::Error::other("replaced an existing file"));
        };
        let problem = Problem::from(error);
        let cause = ErrorKind::AlreadyExists;
        assert_eq!(
            problem.to_string(),
            format!(
                "cannot rename {} to {}: {cause}",
                source.display(),
                destination.display()
            )
        );
        assert_eq!(
            problem.short_reason(),
            format!("cannot rename a file: {cause}")
        );
        Ok(())
    }
}
