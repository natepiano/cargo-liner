//! The bounded read of one JSON file of a mailbox.

use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde::de::IgnoredAny;

use super::constants::SCHEDULE_LIMITS;
#[cfg(test)]
use super::fixture;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::bounded::json_shape::ShapeLimits;
use crate::budget::Budget;
use crate::support::regular_file;

/// Why a mailbox file gave no value.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RecordError {
    #[error("the file does not exist")]
    Missing,
    #[error("the file cannot be opened")]
    Open(#[source] Error),
    #[error("the path holds no regular file")]
    NotRegular(#[source] Error),
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Json(#[from] JsonError),
}

impl RecordError {
    /// Whether the content is absent or damaged, so that a later read finds no value. An error of
    /// the system or of the budget can go away.
    pub(crate) const fn is_lost(&self) -> bool {
        matches!(self, Self::Missing) || self.is_damaged()
    }

    /// Whether the file exists and its content gives no value.
    pub(super) const fn is_damaged(&self) -> bool {
        matches!(
            self,
            Self::NotRegular(_) | Self::Json(_) | Self::Read(ReadError::TooLarge)
        )
    }
}

/// The limits of a file that holds a list of at most `entries` entries.
pub(crate) const fn list_limits(
    entries: usize,
    entry_bytes: usize,
    entry_values: usize,
) -> ShapeLimits {
    ShapeLimits {
        bytes: entries
            .saturating_mul(entry_bytes)
            .saturating_add(SCHEDULE_LIMITS.bytes),
        values: entries
            .saturating_mul(entry_values)
            .saturating_add(SCHEDULE_LIMITS.values),
        ..SCHEDULE_LIMITS
    }
}

pub(crate) fn read<T: DeserializeOwned>(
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
    #[cfg(test)]
    fixture::before_read(path);
    let file = regular_file::open(path).map_err(|error| match error.kind() {
        ErrorKind::NotFound => RecordError::Missing,
        ErrorKind::InvalidInput => RecordError::NotRegular(error),
        _ => RecordError::Open(error),
    })?;
    Ok(bounded::read_capped(file, limits.bytes, budget)?)
}

/// The JSON form of `value`, which a read with the same `limits` accepts.
pub(super) fn to_bytes<T: Serialize>(value: &T, limits: ShapeLimits) -> Result<Vec<u8>, JsonError> {
    let json = serde_json::to_vec(value)?;
    json_shape::parse::<IgnoredAny>(&json, limits)?;
    Ok(json)
}
