//! Check stored ancestry and group the remaining follow reads by source.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::reads;
use super::reads::LedgerChanged;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;

#[derive(Deserialize)]
pub(super) struct FollowInputs {
    tip:    String,
    ids:    Vec<String>,
    proofs: BTreeMap<String, AncestryProof>,
}

#[derive(Deserialize)]
struct AncestryProof {
    witness:  String,
    ancestry: Vec<(String, bool)>,
    in_place: bool,
}

impl FollowInputs {
    pub(super) fn read(self, db: &Connection, repo: &Path) -> Result<Value, Box<dyn Error>> {
        let revision = reads::revision(db)?;
        let mut source = FindingSource::open(repo)?;
        let mut statement = db.prepare(
            "SELECT h.finding_id,h.path,h.state,coalesce(t.state,''),coalesce(nullif(h.followed_at,''),h.anchor_commit),
             coalesce(t.checkpoint,''),coalesce(t.base,'')
             FROM json_each(?1) i JOIN held_findings h ON h.finding_id=i.value
             LEFT JOIN tickets t ON t.id=h.ticket ORDER BY i.key")?;
        let mut rows = statement.query([serde_json::to_string(&self.ids)?])?;
        let mut answers = Vec::new();
        for id in self.ids {
            let row = rows.next()?.ok_or(LedgerChanged("follow groups"))?;
            if row.get::<_, String>(0)? != id {
                return Err(LedgerChanged("follow groups").into());
            }
            if let Some(proof) = self.proofs.get(&id) {
                let mut valid = source.is_ancestor(&proof.witness, &self.tip)?;
                for (commit, expected) in &proof.ancestry {
                    if !valid {
                        break;
                    }
                    valid = source.is_ancestor(commit, &self.tip)? == *expected;
                }
                if valid {
                    answers.push(json!({"reuse":proof.in_place}));
                    continue;
                }
            }
            let path: String = row.get(1)?;
            let state: String = row.get(2)?;
            let ticket: String = row.get(3)?;
            let commit: String = row.get(4)?;
            let checkpoint: String = row.get(5)?;
            let base: String = row.get(6)?;
            let answer = if !matches!(state.as_str(), "unfiled" | "filed")
                || Path::new(&path).extension().is_none_or(|ext| ext != "rs")
                || state == "unfiled" && matches!(ticket.as_str(), "assigned" | "checkpointed")
            {
                json!({"not_read":[]})
            } else if commit.is_empty() {
                if checkpoint.is_empty() && base.is_empty() {
                    json!({"not_read":[]})
                } else {
                    json!({"group":[checkpoint,base]})
                }
            } else if !matches!(source.resolve_commit(&commit)?, CommitResolution::Resolved(value) if value == &commit)
            {
                json!({"group":[commit]})
            } else if !source.is_ancestor(&commit, &self.tip)? {
                json!({"not_read":[commit,self.tip]})
            } else if source.changed_paths(&commit, &self.tip)?.contains(&path) {
                json!({"group":[commit]})
            } else {
                json!({"in_place":[commit,self.tip]})
            };
            answers.push(answer);
        }
        Ok(json!({"revision":revision,"answers":answers}))
    }
}
