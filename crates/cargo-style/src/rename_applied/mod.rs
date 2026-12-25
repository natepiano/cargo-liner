//! Prove whether a finding's rename is present at the synced commit.

mod applied_reader;
mod constants;
mod file;
mod qualified;

use serde::Serialize;

pub(crate) use self::applied_reader::AppliedReader;
pub(crate) use self::applied_reader::AppliedReading;
pub(crate) use self::applied_reader::applied_at;
pub(crate) use self::applied_reader::binding_result;
pub(crate) use self::qualified::declaration_sites;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::TreeFile;
use crate::ledger_read::FindingEdit;
use crate::rename_admission::MissingPolicyFlag;
use crate::rename_admission::OuterBinding;
use crate::rename_admission::RenameRefusal;
use crate::rename_classifiers::QualifiedRename;
use crate::rename_classifiers::RenameIntent;

#[derive(Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum RenameApplied {
    AppliedInCode,
    #[serde(rename = "applied_in_code")]
    AppliedInlineModule {
        inline_module: InlineModuleRename,
    },
    NotApplied {
        path: String,
    },
    NoAppliedCheck {
        kind: String,
    },
    Blocked(OuterBinding),
    Unproved(RenameRefusal),
}

#[derive(Clone, Serialize)]
pub(crate) struct InlineModuleRename {
    pair:           InlineModulePair,
    parent_modules: Vec<String>,
}

#[derive(Clone, Serialize)]
struct InlineModulePair {
    qualifier: Vec<String>,
    parent:    String,
    old:       String,
    new:       String,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum AppliedError {
    #[error("cannot read rename applied source {path} at {commit}")]
    Source {
        path:   String,
        commit: String,
        source: FindingSourceFailure,
    },
    #[error("unknown ticket {0}")]
    MissingTicket(String),
    #[error(transparent)]
    MissingPolicy(#[from] MissingPolicyFlag),
}

pub(crate) fn checkpoint_edit(
    edit: &FindingEdit,
    path: &str,
    bytes: &[u8],
) -> Option<RenameApplied> {
    let RenameIntent::Qualified(rename) = RenameIntent::read(path, edit) else {
        return None;
    };
    Some(qualified::check(&rename, path, &TreeFile::Bytes(bytes)))
}

/// Check a qualified rename in a file that the same proposal renames.
///
/// The approval names the module by the old path. The source is at `destination`.
pub(crate) fn applied_in_renamed_file(
    rename: &QualifiedRename<'_>,
    path: &str,
    destination: &str,
    target: &str,
    source: &mut FindingSource<'_>,
) -> Result<RenameApplied, AppliedError> {
    let file = read_source(source, target, destination)?;
    Ok(qualified::check(rename, path, &file))
}

fn read_source<'a>(
    source: &'a mut FindingSource<'_>,
    commit: &str,
    path: &str,
) -> Result<TreeFile<'a>, AppliedError> {
    source
        .raw_file(commit, path)
        .map_err(|source| AppliedError::Source {
            path: path.to_owned(),
            commit: commit.to_owned(),
            source,
        })
}

#[cfg(test)]
mod qualified_tests;
