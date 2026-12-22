//! Resolve split paths and saved references at the requested commits.
use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use crate::finding_source::CommitResolution;
use crate::finding_source::EntryKind;
use crate::finding_source::FindingSource;
use crate::finding_source::TreeBlobs;
use crate::footprint::TicketReservation;
use crate::ledger_read::FindingEdit;
use crate::rename_classifiers::RenameClassifiers;
use crate::stage_times;
use crate::stage_times::Stage;
use crate::ticket;
use crate::request::NameWordClass;

#[derive(Deserialize)]
pub(super) struct TicketPaths {
    repo:      PathBuf,
    selection: Selection,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Selection {
    Expand {
        plan:    TicketReservation,
        commits: Vec<String>,
    },
    Proposal {
        input:      Value,
        word_class: NameWordClass,
    },
    YieldFindings {
        ledger: PathBuf,
        id:     String,
        named:  Vec<String>,
    },
    Split {
        base:  String,
        path:  String,
        kind:  String,
        after: String,
    },
    Classify {
        base:  String,
        paths: Vec<String>,
    },
    References {
        commits:    Vec<String>,
        names:      Vec<String>,
        attributes: bool,
    },
}

impl TicketPaths {
    pub(super) fn read(self) -> Value {
        stage_times::during!(Stage::Git, || self.select())
            .unwrap_or_else(|error| json!({"error":error}))
    }

    fn select(self) -> Result<Value, String> {
        let (base, paths) = match self.selection {
            Selection::Expand { plan, commits } => {
                return plan
                    .with_references(&self.repo, &commits)
                    .map_err(|error| error.to_string());
            },
            Selection::Proposal { input, word_class } => {
                return TicketReservation::complete_proposal(&self.repo, input, word_class)
                    .map_err(|error| error.to_string());
            },
            Selection::YieldFindings { ledger, id, named } => {
                let request = json!({"operation":"yield_findings","id":id,"named":named});
                return ticket::read_snapshot(
                    &ledger,
                    &self.repo,
                    "yield-findings",
                    request,
                )
                .map_err(|error| crate::error_chain(error.as_ref()).replace(['\r', '\n'], " "));
            },
            Selection::Split {
                base,
                path,
                kind,
                after,
            } => {
                let edit = FindingEdit {
                    kind: kind.into(),
                    before: String::new(),
                    after,
                };
                let paths = RenameClassifiers::new()
                    .and_then(|rules| rules.split_destinations(&path, &edit))
                    .map_err(|error| error.to_string())?;
                (base, paths)
            },
            Selection::Classify { base, paths } => (base, paths),
            Selection::References {
                commits,
                names,
                attributes,
            } => {
                let mut source =
                    FindingSource::open(&self.repo).map_err(|error| error.to_string())?;
                let mut paths = BTreeSet::new();
                TicketReservation::extend_paths(
                    &mut source,
                    commits.iter().map(String::as_str),
                    &names,
                    attributes,
                    &mut paths,
                )
                .map_err(|error| error.to_string())?;
                return Ok(json!({"paths":paths}));
            },
        };
        if paths.is_empty() {
            return Ok(json!({"new":[],"existing":[]}));
        }
        let mut source = FindingSource::open(&self.repo).map_err(|error| error.to_string())?;
        let base = if base.is_empty() {
            "HEAD".to_owned()
        } else {
            base
        };
        let base = if base.len() == 40 && base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            base
        } else {
            match source
                .resolve_commit(&base)
                .map_err(|error| error.to_string())?
            {
                CommitResolution::Resolved(commit) => commit.clone(),
                CommitResolution::Unresolved => return Err(format!("cannot resolve {base}")),
            }
        };
        let TreeBlobs::Listed(entries) = source.tree(&base).map_err(|error| error.to_string())?
        else {
            return Err(format!(
                "the tree at {base} contains a path that is not UTF-8"
            ));
        };
        let (existing, new): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| {
            entries
                .get(path.trim_end_matches('/'))
                .is_some_and(|entry| entry.kind == EntryKind::Directory)
                || entries
                    .get(path)
                    .is_some_and(|entry| entry.kind == EntryKind::Blob)
        });
        Ok(json!({"new":new,"existing":existing}))
    }
}
