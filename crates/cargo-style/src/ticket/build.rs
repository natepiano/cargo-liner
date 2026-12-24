//! Choose build effects from one ledger snapshot.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::path::PathBuf;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::build_marks;
use super::build_marks::BuildInputs;
use super::build_marks::Marks;
use super::bulk;
use super::reads;
use super::reads::AppliedEdit;
use super::recheck;
use crate::blob_reader::BlobReader;
use crate::coverage::NewerJudgment;
use crate::coverage::SupersedingJudgments;
use crate::finding::FindingFailure;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::decisions::DecisionRows;
use crate::rename_admission;
use crate::rename_applied;
use crate::rule_snapshot;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites::Catalog;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Decision {
    Superseding {
        checkout:   PathBuf,
        pins:       RuleSnapshot,
        candidates: Vec<[String; 3]>,
    },
    Checkpoint {
        ids:        Vec<String>,
        edits:      Vec<AppliedEdit>,
        checkpoint: String,
        branch:     String,
        policy:     PathBuf,
    },
    MarkBuilt {
        id:     String,
        policy: Option<PathBuf>,
    },
    MarkBuiltAtMerge {
        #[serde(default)]
        name_error: String,
        names:      Vec<String>,
        merge:      String,
        by:         Option<String>,
        policy:     Option<PathBuf>,
    },
    #[serde(untagged)]
    Marks(Marks),
}

pub(super) fn read(
    db: &Connection,
    repo: &Path,
    decision: Decision,
) -> Result<Value, Box<dyn Error>> {
    let revision = reads::revision(db)?;
    let mut effects = Vec::new();
    match decision {
        Decision::Superseding {
            checkout,
            pins,
            candidates,
        } => {
            return superseding(db, repo, &checkout, &pins, &candidates, revision);
        },
        Decision::Checkpoint {
            ids,
            edits,
            checkpoint,
            branch,
            policy,
        } => {
            let (mut findings, at_checkpoint) = if let Some(checked) =
                reads::checkpoint_proofs(repo, &ids, &edits, &checkpoint, &branch)?
            {
                let at_tip = BlobReader::open(repo)?.branch_at_checkpoint(&branch, &checkpoint);
                (checked.findings, at_tip)
            } else {
                let rows = recheck::proofs(
                    &mut FindingSource::open(repo)?,
                    db,
                    Some(&policy),
                    revision,
                    checkpoint,
                    ids,
                )?;
                (rows, false)
            };
            classify_findings(&mut findings)?;
            return Ok(
                json!({"revision":revision,"findings":findings,"at_checkpoint":at_checkpoint}),
            );
        },
        Decision::MarkBuilt { id, policy } => {
            if build_marks::state(db, &id)? != "built" {
                let (ticket, checkpoint) = build_marks::merged(db, &id, false)?;
                let rows = recheck::proofs(
                    &mut FindingSource::open(repo)?,
                    db,
                    policy.as_deref(),
                    revision,
                    checkpoint,
                    vec![id],
                )?;
                return results(revision, &rows, &format!("{ticket} checkpoint"), Some(""));
            }
        },
        Decision::MarkBuiltAtMerge {
            name_error,
            names,
            merge,
            by,
            policy,
        } => {
            let mut source = FindingSource::open(repo)?;
            let MergePlan {
                commit,
                ids,
                refusal,
            } = at_merge(db, &mut source, &merge, &names, &name_error)?;
            let rows = if ids.is_empty() {
                Vec::new()
            } else {
                recheck::proofs(
                    &mut source,
                    db,
                    policy.as_deref(),
                    revision,
                    commit.clone(),
                    ids,
                )?
            };
            let mut reply = results(revision, &rows, &merge, by.as_deref())?;
            if let Some(reason) = refusal
                && reply.get("refusal").is_none()
            {
                return Err(reason.into());
            }
            reply["commit"] = json!(commit);
            return Ok(reply);
        },
        Decision::Marks(marks) => effects = marks.effects(db)?,
    }
    Ok(json!({"revision":revision,"effects":effects}))
}

fn results(
    revision: u64,
    rows: &[Value],
    target: &str,
    by: Option<&str>,
) -> Result<Value, Box<dyn Error>> {
    let mut effects = Vec::new();
    for row in rows {
        let id = row["id"].as_str().ok_or("missing finding identity")?;
        let check = recheck::outcome(row)?;
        let person = match check["status"].as_str() {
            Some("applied_in_code") => "",
            Some("blocked" | "unproved") => {
                let reason = check["reason"].as_str().ok_or("missing refusal reason")?;
                return Ok(
                    json!({"revision":revision,"refusal":format!("{id}: {reason}"),
                    "effects":[{"block":{"identity":id,"disposition":bulk::disposition(check)?}}]}),
                );
            },
            Some("not_applied") => {
                let path = check["path"].as_str().ok_or("missing rename path")?;
                return Err(format!("{id}: rename not applied in {path} at {target}").into());
            },
            Some("no_applied_check") => {
                let kind = check["kind"].as_str().ok_or("missing finding kind")?;
                by.ok_or_else(||format!("{id}: {kind} has no applied check at {target}; pass --by after reading the code"))?
            },
            _ => return Err("unknown applied evidence".into()),
        };
        effects.push(json!({"built":{"identity":id,"person":person}}));
    }
    Ok(json!({"revision":revision,"effects":effects}))
}

// Check earlier findings before reporting a later history refusal.
struct MergePlan {
    commit:  String,
    ids:     Vec<String>,
    refusal: Option<String>,
}

fn at_merge(
    db: &Connection,
    source: &mut FindingSource<'_>,
    merge: &str,
    names: &[String],
    name_error: &str,
) -> Result<MergePlan, Box<dyn Error>> {
    let CommitResolution::Resolved(commit) = source.resolve_commit(merge)? else {
        return Err(format!("{merge}: no such commit").into());
    };
    let commit = commit.clone();
    let tip: String = db
        .query_row("SELECT tip FROM sync WHERE id=1", [], |row| row.get(0))
        .optional()?
        .ok_or("no synced tip; run set-tip first")?;
    if !source.is_ancestor(&commit, &tip)? {
        return Err(format!("{merge} is not on the synced branch at {tip:.7}").into());
    }
    if !name_error.is_empty() {
        return Err(name_error.to_owned().into());
    }
    let ids = build_marks::named(db, names)?;
    let mut links = BTreeMap::<String, BTreeMap<String, String>>::new();
    let mut judging = BTreeMap::new();
    let mut revisions = BTreeMap::new();
    let mut query = db.prepare(
        "SELECT j.checkpoint,j.base FROM held_findings h
        JOIN tickets j ON j.id=h.ticket WHERE h.finding_id=?",
    )?;
    for id in &ids {
        let build = build_marks::filed(db, id, false)?;
        if !build.is_empty()
            && let Some(checkpoint) = db
                .query_row(
                    "SELECT checkpoint FROM tickets WHERE id=? AND state!='dropped'",
                    [&build],
                    |row| row.get(0),
                )
                .optional()?
        {
            links
                .entry(id.clone())
                .or_default()
                .insert(build, checkpoint);
        }
        if let Some(pair) = query
            .query_row([id], |row| Ok([row.get::<_, String>(0)?, row.get(1)?]))
            .optional()?
        {
            for revision in &pair {
                if !revision.is_empty() {
                    revisions.insert(
                        revision.clone(),
                        CommitResolution::Resolved(revision.clone()),
                    );
                }
            }
            judging.insert(id.clone(), pair);
        }
    }
    let _ = source.confirm_follow_commits(revisions);
    listing_tickets(db, &ids, &mut links)?;
    check_history(source, merge, commit, ids, &judging, &links)
}

fn check_history(
    source: &mut FindingSource<'_>,
    merge: &str,
    commit: String,
    ids: Vec<String>,
    judging: &BTreeMap<String, [String; 2]>,
    links: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<MergePlan, Box<dyn Error>> {
    let mut checked = Vec::new();
    for id in ids {
        if let Some(pair) = judging.get(&id) {
            for revision in pair {
                if !revision.is_empty()
                    && let CommitResolution::Resolved(judged) = source.resolve_commit(revision)?
                {
                    let judged = judged.clone();
                    if judged != commit && source.is_ancestor(&commit, &judged)? {
                        return Ok(MergePlan {
                            commit,
                            ids: checked,
                            refusal: Some(format!(
                                "{id}: {merge} is older than {judged:.7}, where the finding was judged"
                            )),
                        });
                    }
                    break;
                }
            }
        }
        if let Some(linked) = links.get(&id) {
            for (ticket, checkpoint) in linked {
                if !checkpoint.is_empty() && !source.is_ancestor(checkpoint, &commit)? {
                    return Ok(MergePlan {
                        commit,
                        ids: checked,
                        refusal: Some(format!(
                            "{id}: {merge} does not contain {ticket}'s checkpoint {checkpoint:.7}"
                        )),
                    });
                }
            }
        }
        checked.push(id);
    }
    Ok(MergePlan {
        commit,
        ids: checked,
        refusal: None,
    })
}

fn listing_tickets(
    db: &Connection,
    ids: &[String],
    links: &mut BTreeMap<String, BTreeMap<String, String>>,
) -> Result<(), Box<dyn Error>> {
    let mut tickets = db.prepare(
        "SELECT id,checkpoint,finding_ids FROM tickets WHERE state!='dropped' AND checkpoint!=''",
    )?;
    let mut rows = tickets.query([])?;
    while let Some(row) = rows.next()? {
        let ticket: String = row.get(0)?;
        let checkpoint: String = row.get(1)?;
        for id in serde_json::from_str::<Vec<String>>(row.get_ref(2)?.as_str()?)? {
            if ids.binary_search(&id).is_ok() {
                links
                    .entry(id)
                    .or_default()
                    .insert(ticket.clone(), checkpoint.clone());
            }
        }
    }
    Ok(())
}

pub(super) fn prove(repo: &Path, inputs: BuildInputs) -> Result<Value, Box<dyn Error>> {
    if inputs.edits.iter().any(|edit| {
        edit.kind == "rename" && !rename_admission::is_qualified_pair(&edit.before, &edit.after)
    }) {
        // A local binding needs the ticket companions and the original anchor.
        return Ok(json!({"status":"binding_proof"}));
    }
    if !inputs.ticket.is_empty()
        && let [edit] = inputs.edits.as_slice()
        && edit.kind == "rename"
    {
        let change = FindingEdit {
            kind:   edit.kind.clone().into(),
            before: edit.before.clone(),
            after:  edit.after.clone(),
        };
        let path = edit.path.as_str();
        if let Some(blobs) =
            BlobReader::open(repo)?.checkpoint_blobs(&inputs.target, &[path].into())
            && let Some(bytes) = blobs.get(path)
            && let Some(applied) = rename_applied::checkpoint_edit(&change, path, bytes)
        {
            let row = json!({"id":edit.id,"rename_admission":{"status":"non_local_reference_companion"},"rename_applied":applied});
            return results(
                inputs.revision,
                &[row],
                &format!("{} checkpoint", inputs.ticket),
                Some(""),
            );
        }
    }
    let mut source = FindingSource::open(repo)?;
    let merge = inputs.ticket.is_empty();
    let target = &inputs.target;
    if !merge && (target.is_empty() || target.starts_with('-')) {
        return Err(FindingFailure::Usage.into());
    }
    let CommitResolution::Resolved(commit) = source.resolve_commit(target)? else {
        if merge {
            return Err(format!("{target}: no such commit").into());
        }
        return Err(FindingFailure::UnresolvedRenameTarget(target.clone()).into());
    };
    let commit = commit.clone();
    let mut limit = inputs.edits.len();
    let mut refusal = None;
    let label = if merge {
        if !source.is_ancestor(&commit, &inputs.tip)? {
            return Err(
                format!("{target} is not on the synced branch at {:.7}", inputs.tip).into(),
            );
        }
        let ids = inputs.edits.iter().map(|e| e.id.clone()).collect();
        let judging = inputs
            .edits
            .iter()
            .map(|e| (e.id.clone(), e.judging.clone()))
            .collect();
        let links = inputs
            .edits
            .iter()
            .map(|e| (e.id.clone(), e.links.clone()))
            .collect();
        let plan = check_history(&mut source, target, commit.clone(), ids, &judging, &links)?;
        limit = plan.ids.len();
        refusal = plan.refusal;
        target.clone()
    } else {
        format!("{} checkpoint", inputs.ticket)
    };
    let mut rows = Vec::with_capacity(limit);
    for edit in inputs.edits.into_iter().take(limit) {
        let change = FindingEdit {
            kind:   edit.kind.into(),
            before: edit.before,
            after:  edit.after,
        };
        let applied = rename_applied::applied_at(&change, &edit.path, &commit, &mut source)
            .map_err(|error| FindingFailure::Applied {
                id:     edit.id.clone(),
                path:   edit.path,
                tip:    commit.clone(),
                source: Box::new(error),
            })?;
        rows.push(json!({"id":edit.id,"rename_admission":{"status":"non_local_reference_companion"},"rename_applied":applied}));
    }
    let mut reply = results(inputs.revision, &rows, &label, inputs.by.as_deref())?;
    if let Some(reason) = refusal {
        return Err(reason.into());
    }
    reply["commit"] = json!(commit);
    Ok(reply)
}

fn superseding(
    db: &Connection,
    repo: &Path,
    checkout: &Path,
    pins: &RuleSnapshot,
    candidates: &[[String; 3]],
    revision: u64,
) -> Result<Value, Box<dyn Error>> {
    let tip: String = db.query_row("SELECT tip FROM sync WHERE id=1", [], |row| row.get(0))?;
    let rows = DecisionRows::read_for_withdrawal(db, &serde_json::to_string(candidates)?)?;
    let catalog = Catalog::read(checkout)?;
    let mut source = FindingSource::open(repo)?;
    let mut reader = SupersedingJudgments::read(db, &tip)?;
    let mut checked = BTreeMap::new();
    for finding in rows.findings {
        let rule = catalog.rule(rule_snapshot::base_rule(&finding.rule))?;
        if let NewerJudgment::Settled(judgment) = reader.judge(&mut source, pins, &finding, rule)? {
            let mut reason = serde_json::to_value(judgment)?;
            reason["kind"] = json!("superseding_judgment");
            let _ = checked.insert(finding.id, reason);
        }
    }
    Ok(json!({"revision":revision,"checked":checked}))
}

fn classify_findings(findings: &mut [Value]) -> Result<(), Box<dyn Error>> {
    for row in findings {
        let cause = recheck::outcome(row)?.clone();
        let fields = row.as_object_mut().ok_or("expected a finding object")?;
        let effect = match cause["status"].as_str() {
            Some("applied_in_code") => {
                fields.insert("outcome".into(), json!("applied"));
                continue;
            },
            Some("not_applied") => json!("not_applied"),
            Some("no_applied_check") => json!("unchecked"),
            Some("blocked" | "unproved") => json!({"blocked":bulk::disposition(&cause)?}),
            _ => return Err("unknown applied evidence".into()),
        };
        fields.insert("failure".into(), cause);
        fields.insert("outcome".into(), effect);
    }

    Ok(())
}
