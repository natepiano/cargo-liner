//! The bounded read of one JSON file of a mailbox.

use std::fs::File;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;

use serde::de::DeserializeOwned;

use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::bounded::json_shape::ShapeLimits;
use crate::budget::Budget;

/// Why a mailbox file gave no value.
#[derive(Debug, thiserror::Error)]
pub(super) enum RecordError {
    #[error("the file does not exist")]
    Missing,
    #[error("the file cannot be opened")]
    Open(#[source] Error),
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Json(#[from] JsonError),
}

pub(super) fn read<T: DeserializeOwned>(
    path: &Path,
    limits: ShapeLimits,
    budget: &mut Budget,
) -> Result<T, RecordError> {
    Ok(json_shape::parse(
        &read_bytes(path, limits, budget)?,
        limits,
    )?)
}

pub(super) fn read_bytes(
    path: &Path,
    limits: ShapeLimits,
    budget: &mut Budget,
) -> Result<Vec<u8>, RecordError> {
    let file = File::open(path).map_err(|error| match error.kind() {
        ErrorKind::NotFound => RecordError::Missing,
        _ => RecordError::Open(error),
    })?;
    Ok(bounded::read_capped(file, limits.bytes, budget)?)
}
