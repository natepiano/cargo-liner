//! The disposable generation-stamped projection of the append-only journal.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::FileOperationError;
use super::constants::CREATE_TEMPORARY_PROJECTION;
use super::constants::CURRENT_PROJECTION_SCHEMA_VERSION;
use super::constants::PROJECTION_TEMPORARY_FILE_NAME;
use super::constants::READ_PROJECTION;
use super::constants::REPLACE_PROJECTION;
use super::constants::WRITE_TEMPORARY_PROJECTION;
use super::journal::JournalFingerprint;
use super::journal::JournalReplay;
use super::journal::ReplayCore;
use crate::ids::JournalByteOffset;
use crate::ids::ProjectionGeneration;
use crate::ids::RepoInstanceId;
use crate::ids::SchemaVersion;

/// A journal movement stamp; it is not a validation of journal contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum JournalPosition {
    /// A published generation paired with the journal's observed byte length.
    Published {
        generation:  ProjectionGeneration,
        byte_offset: JournalByteOffset,
    },
    /// The disposable projection cannot be decoded and must be rebuilt from the journal.
    Undecodable { byte_offset: JournalByteOffset },
    /// The journal exists but its disposable projection has not been published.
    Unpublished { byte_offset: JournalByteOffset },
}

impl JournalPosition {
    /// Name the generation and byte boundary represented by one replay.
    pub(crate) const fn new(
        generation: ProjectionGeneration,
        byte_offset: JournalByteOffset,
    ) -> Self {
        Self::Published {
            generation,
            byte_offset,
        }
    }
}

/// Read only the small projection stamp, paired with an independently observed journal length.
pub(super) fn read_position(
    projection_path: &Path,
    byte_offset: JournalByteOffset,
) -> Result<JournalPosition, ProjectionError> {
    match read_once(projection_path) {
        Ok(ProjectionRead::Present(projection)) => {
            Ok(JournalPosition::new(projection.generation, byte_offset))
        },
        Ok(ProjectionRead::Missing) => Ok(JournalPosition::Unpublished { byte_offset }),
        Err(
            ProjectionError::Deserialization(..) | ProjectionError::UnsupportedSchemaVersion(..),
        ) => Ok(JournalPosition::Undecodable { byte_offset }),
        Err(error) => Err(error),
    }
}

/// The journal position that a replay proves.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct ReplayPosition {
    pub(super) generation: ProjectionGeneration,
    pub(super) end_offset: JournalByteOffset,
    fingerprint:           JournalFingerprint,
}

impl ReplayPosition {
    /// The byte offset after the last complete record.
    pub(crate) const fn end_offset(self) -> JournalByteOffset { self.end_offset }

    /// An incomplete record or an append can extend the file beyond the replay.
    pub(crate) fn matches_length(path: &Path, end_offset: JournalByteOffset) -> bool {
        fs::metadata(path).is_ok_and(|file| file.len() == u64::from(end_offset))
    }
}

impl From<&JournalReplay> for ReplayPosition {
    fn from(replay: &JournalReplay) -> Self {
        Self {
            generation:  replay.generation,
            end_offset:  replay.end_offset,
            fingerprint: replay.fingerprint,
        }
    }
}

impl From<&ReplayCore> for ReplayPosition {
    fn from(core: &ReplayCore) -> Self {
        Self {
            generation:  core.generation,
            end_offset:  core.end_offset,
            fingerprint: core.fingerprint,
        }
    }
}

/// The version field that determines whether this binary can decode a projection cache.
#[derive(Deserialize)]
struct ProjectionSchemaHeader {
    schema_version: SchemaVersion,
}

/// The serialized cache reconstructed solely from the journal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Projection {
    /// The projection schema used to create this cache.
    schema_version:      SchemaVersion,
    /// The clone identity that owns this ledger.
    repo_instance_id:    RepoInstanceId,
    /// The byte length of the journal represented here.
    journal_end_offset:  JournalByteOffset,
    /// The generation published by the last journal mutation.
    generation:          ProjectionGeneration,
    /// A digest that detects journal changes without trusting cache contents.
    journal_fingerprint: JournalFingerprint,
}

impl Projection {
    /// Derive a projection from a complete replay.
    pub(super) fn from_replay(repo_instance_id: RepoInstanceId, replay: &JournalReplay) -> Self {
        Self::from_position(repo_instance_id, replay.into())
    }

    pub(super) fn from_position(repo_instance_id: RepoInstanceId, replay: ReplayPosition) -> Self {
        Self {
            schema_version: SchemaVersion::from(CURRENT_PROJECTION_SCHEMA_VERSION),
            repo_instance_id,
            journal_end_offset: replay.end_offset,
            generation: replay.generation,
            journal_fingerprint: replay.fingerprint,
        }
    }

    /// Publish this projection through a temporary file and atomic rename.
    ///
    /// Neither the temporary file nor the ledger directory is synced. A crash can leave torn
    /// projection bytes or the previous complete projection, which is behind the synced journal;
    /// `read_validated` returns `RebuildRequired` for both. A caller that shrinks the journal after
    /// this publish syncs the directory itself, because a lost rename would then leave a
    /// projection ahead of the journal.
    pub(super) fn publish(
        &self,
        ledger_directory: &Path,
        projection_path: &Path,
    ) -> Result<(), ProjectionError> {
        let temporary_path = ledger_directory.join(PROJECTION_TEMPORARY_FILE_NAME);
        let serialized_projection = serde_json::to_vec_pretty(self)
            .map_err(|error| ProjectionError::Serialization(projection_path.to_owned(), error))?;
        let mut temporary_file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary_path)
            .map_err(FileOperationError::at(
                CREATE_TEMPORARY_PROJECTION,
                &temporary_path,
            ))?;
        temporary_file
            .write_all(&serialized_projection)
            .and_then(|()| temporary_file.write_all(b"\n"))
            .map_err(FileOperationError::at(
                WRITE_TEMPORARY_PROJECTION,
                &temporary_path,
            ))?;
        fs::rename(temporary_path, projection_path)
            .map_err(FileOperationError::at(REPLACE_PROJECTION, projection_path))?;
        Ok(())
    }

    /// Verify that this cache does not claim facts the journal cannot replay.
    fn validate_against(
        &self,
        projection_path: &Path,
        repo_instance_id: RepoInstanceId,
        replay: ReplayPosition,
    ) -> Result<(), ProjectionError> {
        validate_projection_schema_version(projection_path, self.schema_version)?;
        if self.repo_instance_id != repo_instance_id {
            return Err(ProjectionError::RepositoryIdentityMismatch(
                projection_path.to_owned(),
            ));
        }
        if self.has_newer_generation_than(replay) || self.claims_more_journal_bytes_than(replay) {
            return Err(ProjectionError::CacheAhead(projection_path.to_owned()));
        }
        if self.matches_replay_point(replay) && self.has_different_journal_fingerprint_than(replay)
        {
            return Err(ProjectionError::JournalFingerprintMismatch(
                projection_path.to_owned(),
            ));
        }
        Ok(())
    }

    fn has_newer_generation_than(&self, replay: ReplayPosition) -> bool {
        self.generation > replay.generation
    }

    fn uses_current_schema(&self) -> bool {
        self.schema_version == SchemaVersion::from(CURRENT_PROJECTION_SCHEMA_VERSION)
    }

    fn claims_more_journal_bytes_than(&self, replay: ReplayPosition) -> bool {
        self.journal_end_offset > replay.end_offset
    }

    fn matches_replay_point(&self, replay: ReplayPosition) -> bool {
        let generation_matches = self.generation == replay.generation;
        let byte_offset_matches = self.journal_end_offset == replay.end_offset;
        generation_matches && byte_offset_matches
    }

    fn has_different_journal_fingerprint_than(&self, replay: ReplayPosition) -> bool {
        self.journal_fingerprint != replay.fingerprint
    }
}

/// The cache's observed state at one point in time.
enum ProjectionRead {
    /// A complete projection was present.
    Present(Projection),
    /// No projection has been published yet.
    Missing,
}

/// The publication work required to make a valid projection current.
#[derive(Clone, Copy)]
pub(super) enum ProjectionSynchronization {
    /// The published projection already represents the complete journal replay.
    Current,
    /// The projection is absent or behind and must be rebuilt from the replay.
    RebuildRequired,
}

/// Read the projection once and validate it against the locked journal replay.
///
/// An unsupported projection schema requires a rebuild because the journal replay is independent
/// of this disposable cache. Malformed projection bytes, such as a write torn by a crash, also
/// require a rebuild. A repository identity mismatch remains an error because it does not
/// establish that the file is a projection for this repository.
pub(super) fn read_validated(
    projection_path: &Path,
    repo_instance_id: RepoInstanceId,
    replay: &JournalReplay,
) -> Result<ProjectionSynchronization, ProjectionError> {
    read_validated_at(projection_path, repo_instance_id, replay.into())
}

pub(super) fn read_validated_at(
    projection_path: &Path,
    repo_instance_id: RepoInstanceId,
    replay: ReplayPosition,
) -> Result<ProjectionSynchronization, ProjectionError> {
    match read_once(projection_path) {
        Ok(ProjectionRead::Present(projection)) => {
            projection.validate_against(projection_path, repo_instance_id, replay)?;
            if projection.matches_replay_point(replay) && projection.uses_current_schema() {
                Ok(ProjectionSynchronization::Current)
            } else {
                Ok(ProjectionSynchronization::RebuildRequired)
            }
        },
        Ok(ProjectionRead::Missing)
        | Err(
            ProjectionError::UnsupportedSchemaVersion(..) | ProjectionError::Deserialization(..),
        ) => Ok(ProjectionSynchronization::RebuildRequired),
        Err(error) => Err(error),
    }
}

fn read_once(projection_path: &Path) -> Result<ProjectionRead, ProjectionError> {
    let contents = match fs::read(projection_path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(ProjectionRead::Missing);
        },
        Err(error) => {
            return Err(ProjectionError::Io(FileOperationError::new(
                READ_PROJECTION,
                projection_path,
                error,
            )));
        },
    };
    let schema_header = serde_json::from_slice::<ProjectionSchemaHeader>(&contents)
        .map_err(|error| ProjectionError::Deserialization(projection_path.to_owned(), error))?;
    validate_projection_schema_version(projection_path, schema_header.schema_version)?;
    serde_json::from_slice(&contents)
        .map(ProjectionRead::Present)
        .map_err(|error| ProjectionError::Deserialization(projection_path.to_owned(), error))
}

fn validate_projection_schema_version(
    projection_path: &Path,
    schema_version: SchemaVersion,
) -> Result<(), ProjectionError> {
    if schema_version != SchemaVersion::from(CURRENT_PROJECTION_SCHEMA_VERSION) {
        return Err(ProjectionError::UnsupportedSchemaVersion(
            projection_path.to_owned(),
            schema_version,
        ));
    }
    Ok(())
}

/// A projection cache failure that means the journal cannot be trusted through it.
#[derive(Debug)]
pub(crate) enum ProjectionError {
    /// Filesystem access failed.
    Io(FileOperationError),
    /// The projection could not be serialized.
    Serialization(PathBuf, serde_json::Error),
    /// The projection could not be decoded.
    Deserialization(PathBuf, serde_json::Error),
    /// The projection names an unsupported cache schema.
    UnsupportedSchemaVersion(PathBuf, SchemaVersion),
    /// The projection belongs to a different repository instance.
    RepositoryIdentityMismatch(PathBuf),
    /// The projection is ahead of, or inconsistent with, the journal truth.
    CacheAhead(PathBuf),
    /// The projection describes the current generation but not the journal bytes it claims to
    /// cache.
    JournalFingerprintMismatch(PathBuf),
}

impl Display for ProjectionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Serialization(path, error) => {
                write!(
                    formatter,
                    "could not serialize projection at {}: {error}",
                    path.display()
                )
            },
            Self::Deserialization(path, error) => {
                write!(
                    formatter,
                    "could not decode projection at {}: {error}",
                    path.display()
                )
            },
            Self::UnsupportedSchemaVersion(path, version) => {
                write!(
                    formatter,
                    "projection schema version {version} at {} is unsupported",
                    path.display()
                )
            },
            Self::RepositoryIdentityMismatch(path) => {
                write!(
                    formatter,
                    "projection at {} belongs to a different repository instance",
                    path.display()
                )
            },
            Self::CacheAhead(path) => write!(
                formatter,
                "projection at {} is ahead of the journal. Run cargo-berth init --repair-projection to rebuild the cache from the journal.",
                path.display()
            ),
            Self::JournalFingerprintMismatch(path) => {
                write!(
                    formatter,
                    "projection fingerprint at {} does not match the current journal",
                    path.display()
                )
            },
        }
    }
}

impl std::error::Error for ProjectionError {}

impl From<FileOperationError> for ProjectionError {
    fn from(error: FileOperationError) -> Self { Self::Io(error) }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::ProjectionError;
    use super::read_once;
    use crate::ids::SchemaVersion;
    use crate::ledger::constants::CURRENT_PROJECTION_SCHEMA_VERSION;
    use crate::ledger::constants::PROJECTION_FILE_NAME;

    #[test]
    fn projection_read_error_names_the_path() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let path = root.path();
        let cause = fs::read(path).err().ok_or("expected a directory")?;
        let error = read_once(path).err().ok_or("expected read failure")?;
        assert_eq!(
            error.to_string(),
            format!("Cannot read the projection at {}: {cause}", path.display())
        );
        Ok(())
    }

    #[test]
    fn unsupported_schema_precedes_full_projection_decoding()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary_directory = tempdir()?;
        let projection_path = temporary_directory.path().join(PROJECTION_FILE_NAME);
        let unsupported_schema_version = CURRENT_PROJECTION_SCHEMA_VERSION + 1;
        fs::write(
            &projection_path,
            format!(r#"{{"schema_version":{unsupported_schema_version}}}"#),
        )?;

        assert!(matches!(
            read_once(&projection_path),
            Err(ProjectionError::UnsupportedSchemaVersion(_,version))
                if version == SchemaVersion::from(unsupported_schema_version)
        ));
        Ok(())
    }
}
