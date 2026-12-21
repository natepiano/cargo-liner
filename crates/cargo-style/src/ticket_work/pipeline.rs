//! Check the history of all open ticket pairs with one repository.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::RequestError;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::footprint::TicketReservation;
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
    commits: BTreeSet<String>,
    refs:    BTreeMap<String, String>,
    style:   String,
}

#[derive(Deserialize)]
struct Work {
    plan:  TicketReservation,
    #[serde(skip)]
    paths: HashSet<String>,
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
            pair.commits
                .extend([prior.end.clone(), current.end.clone()]);
            let mut crates = Vec::new();
            for commit in &pair.commits {
                crates.extend(source.tip(commit)?.crates().map(str::to_owned));
            }
            crates.sort_unstable_by_key(|path| Reverse(path.len()));
            for work in [&mut *prior, &mut *current] {
                work.paths = work.plan.reserved_paths();
                work.plan.add_references(
                    &mut source,
                    pair.commits.iter().map(String::as_str),
                    &mut work.paths,
                )?;
                work.changes(&mut source, &pair.style)?;
            }
            let mut paths = match checkpoint::overlap(&prior.paths, &current.paths, &crates) {
                Ok(paths) => paths,
                Err(error) => return Ok(json!([index, error.to_string()])),
            };
            paths.extend(
                prior
                    .plan
                    .crate_overlaps(&current.plan, &prior.paths, &current.paths),
            );
            if !paths.is_empty() {
                return Ok(json!([
                    index,
                    format!(
                        "overlap: {}",
                        paths.into_iter().collect::<Vec<_>>().join(", ")
                    )
                ]));
            }
            if !pair.refs.is_empty() {
                let output = Command::new("git")
                    .arg("-C")
                    .arg(&self.repo)
                    .args(["rev-parse", "--end-of-options"])
                    .args(pair.refs.keys().map(|name| format!("{name}^{{commit}}")))
                    .output()?;
                if !output.status.success() {
                    return Err(RequestError::Format(
                        String::from_utf8_lossy(&output.stderr).into_owned(),
                    ));
                }
                let tips = String::from_utf8_lossy(&output.stdout);
                if tips.lines().ne(std::iter::once("--end-of-options")
                    .chain(pair.refs.values().map(String::as_str)))
                {
                    return Ok(json!([index, "branch moved during footprint check"]));
                }
            }
        }
        Ok(json!(waiting))
    }
}
