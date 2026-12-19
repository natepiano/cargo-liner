//! Prepare worker paths from the reservation and the committed widening.

use std::collections::BTreeSet;
use std::collections::HashSet;

use serde::Deserialize;
use serde::Serialize;

/// Item 1691 supplies the reservation paths grouped by role.
#[derive(Deserialize)]
pub(super) struct Dispatch {
    direct:     BTreeSet<String>,
    references: BTreeSet<String>,
    /// Edits from rename findings and splits with a named destination.
    edits:      BTreeSet<String>,
}

impl Dispatch {
    pub(super) fn paths(&self) -> BTreeSet<&str> {
        self.direct
            .iter()
            .chain(self.references.intersection(&self.edits))
            .map(String::as_str)
            .collect()
    }
}

/// The caller reads the phase files under the ticket paths lock after item 1691 commits.
#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Widen {
    Inactive,
    Active {
        ticket:       String,
        widened:      Vec<String>,
        manifests:    Vec<Manifest>,
        files:        Option<Vec<String>>,
        ticket_paths: Option<String>,
    },
}

#[derive(Deserialize)]
pub(super) struct Manifest {
    round:  u64,
    worker: String,
    paths:  Vec<String>,
}

#[derive(Serialize)]
#[serde(tag = "next", rename_all = "snake_case")]
pub(super) enum Update<'a> {
    Done,
    Retry {
        ticket: &'a str,
    },
    /// The adapter writes only the supplied fields. It preserves other manifest keys.
    Write {
        files:        Option<Vec<&'a str>>,
        manifest:     Option<ManifestUpdate<'a>>,
        ticket_paths: Option<String>,
    },
}

#[derive(Serialize)]
pub(super) struct ManifestUpdate<'a> {
    round: u64,
    paths: Vec<&'a str>,
}

impl Widen {
    pub(super) fn plan(&self) -> Update<'_> {
        let Self::Active {
            ticket,
            widened,
            manifests,
            files,
            ticket_paths,
        } = self
        else {
            return Update::Done;
        };
        let worker = format!("style-ticket-{ticket}");
        let Some(manifest) = manifests
            .iter()
            .filter(|entry| entry.worker == worker)
            .max_by_key(|entry| entry.round)
        else {
            return Update::Retry { ticket };
        };
        let paths = ordered_paths(&manifest.paths, widened.iter().map(String::as_str));
        let listed = files.as_ref().unwrap_or(&manifest.paths);
        let combined = ordered_paths(listed, paths.iter().copied());
        let current = paths.join("\n") + "\n";
        let files = (files.is_none() || combined != *listed).then_some(combined);
        let ticket_paths = (ticket_paths.as_deref() != Some(current.as_str())).then_some(current);
        let manifest = (paths != manifest.paths).then_some(ManifestUpdate {
            round: manifest.round,
            paths,
        });
        if files.is_none() && manifest.is_none() && ticket_paths.is_none() {
            return Update::Done;
        }
        Update::Write {
            files,
            manifest,
            ticket_paths,
        }
    }
}

fn ordered_paths<'a>(existing: &'a [String], added: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    existing
        .iter()
        .map(String::as_str)
        .chain(added)
        .filter(|path| seen.insert(*path))
        .collect()
}
