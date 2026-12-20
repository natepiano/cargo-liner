//! Check the history of all open ticket pairs with one repository.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::RequestError;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::footprint;
use crate::next::checkpoint;

#[derive(Deserialize)]
pub(super) struct Pipeline {
    repo:         PathBuf,
    #[serde(default)]
    pairs:        Vec<Pair>,
    #[serde(default)]
    predecessors: Vec<(String, String, String)>,
}

#[derive(Deserialize)]
struct Pair {
    tickets: [Work; 2],
    crates:  Vec<String>,
    style:   String,
}

#[derive(Deserialize)]
struct Work {
    paths: HashSet<String>,
    roots: HashSet<String>,
    base:  String,
    end:   String,
    peers: Vec<String>,
}

impl Work {
    fn changes(
        &mut self,
        source: &mut FindingSource<'_>,
        style: &str,
    ) -> Result<(), FindingSourceFailure> {
        let mut excluded = BTreeSet::new();
        if !style.is_empty() {
            let _ = excluded.insert(style.to_owned());
        }
        for peer in &self.peers {
            if source.is_ancestor(peer, &self.end)? {
                let _ = excluded.insert(peer.clone());
            }
        }
        self.paths
            .extend(source.ticket_changed_paths(&self.base, &self.end, &excluded)?);
        Ok(())
    }

    fn covered_by<'a>(&'a self, other: &'a Self) -> impl Iterator<Item = String> + 'a {
        self.paths
            .iter()
            .chain(&self.roots)
            .filter(|path| other.roots.iter().any(|root| footprint::under(path, root)))
            .cloned()
    }
}

impl Pipeline {
    pub(super) fn check(mut self) -> Result<Value, RequestError> {
        let mut source = FindingSource::open(&self.repo)?;
        let mut waiting = Vec::new();
        for (id, base, tip) in self.predecessors {
            if base == tip || source.is_ancestor(&base, &tip)? {
                waiting.push(id);
            }
        }
        for (index, pair) in self.pairs.iter_mut().enumerate() {
            let [prior, current] = &mut pair.tickets;
            for work in [&mut *prior, &mut *current] {
                if let Err(error) = work.changes(&mut source, &pair.style) {
                    return Ok(json!([index, error.to_string()]));
                }
            }
            let mut paths = match checkpoint::overlap(&prior.paths, &current.paths, &pair.crates) {
                Ok(paths) => paths,
                Err(error) => return Ok(json!([index, error.to_string()])),
            };
            paths.extend(prior.covered_by(current));
            paths.extend(current.covered_by(prior));
            if !paths.is_empty() {
                return Ok(json!([
                    index,
                    format!(
                        "overlap: {}",
                        paths.into_iter().collect::<Vec<_>>().join(", ")
                    )
                ]));
            }
        }
        Ok(json!(waiting))
    }
}
