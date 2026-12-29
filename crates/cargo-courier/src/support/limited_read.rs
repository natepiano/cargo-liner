use std::fs::File;
use std::io::Error;
use std::io::Read;
use std::path::Path;

use crate::outcome;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadError {
    #[error(transparent)]
    Io(#[from] Error),
    #[error("the input is larger than its limit")]
    TooLarge,
}

pub(crate) fn file(path: &Path, file: File, limit: usize) -> Result<Vec<u8>, ReadError> {
    match read(file, limit) {
        Err(ReadError::Io(error)) => outcome::at("read", path, Err(error)).map_err(ReadError::Io),
        result => result,
    }
}

pub(crate) fn read(reader: impl Read, limit: usize) -> Result<Vec<u8>, ReadError> {
    let mut bytes = Vec::new();
    reader
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(ReadError::TooLarge);
    }
    Ok(bytes)
}
