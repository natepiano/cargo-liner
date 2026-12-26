//! Check filed findings at each merged proposal checkpoint.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

use super::bulk;
use super::reads;
use super::reads::AppliedEdit;
use super::reads::LedgerChanged;
use crate::finding::FindingRequest;
use crate::finding_source::FindingSource;
use crate::rename_admission::PolicyInput;
use crate::stage_times;
use crate::stage_times::Stage;

pub(super) fn merged(
    db: &Connection,
    repo: &Path,
    policy: Option<&Path>,
) -> Result<Value, Box<dyn Error>> {
    let revision = reads::revision(db)?;
    let mut statement = db.prepare(
        "SELECT t.checkpoint,h.* FROM held_findings h
        JOIN tickets t ON t.id=h.build_ticket
        WHERE h.state='filed' AND t.state='merged' AND t.kind='proposal' ORDER BY h.finding_id",
    )?;
    let mut batches = BTreeMap::<String, (Vec<String>, Vec<AppliedEdit>)>::new();
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let (ids, edits) = batches.entry(row.get(0)?).or_default();
        ids.push(row.get("finding_id")?);
        edits.push(AppliedEdit {
            path:   row.get("path")?,
            kind:   row.get("kind")?,
            before: row.get("before")?,
            after:  row.get("after")?,
            line:   usize::try_from(row.get::<_, i64>("line")?)?,
            text:   row.get("text")?,
        });
    }
    let mut evidence = BTreeMap::new();
    let mut source = None;
    for (commit, (ids, edits)) in batches {
        let findings =
            if let Some(checked) = reads::checkpoint_proofs(repo, &ids, &edits, &commit, "")? {
                checked.findings
            } else {
                let reader = match &mut source {
                    Some(reader) => reader,
                    None => source.insert(FindingSource::open(repo)?),
                };
                proofs(reader, db, policy, revision, commit, ids)?
            };
        for row in findings {
            let id = row["id"]
                .as_str()
                .ok_or("missing finding identity")?
                .to_owned();
            evidence.insert(id, row);
        }
    }
    let mut checks = Vec::new();
    let mut failures = Vec::new();
    for (id, row) in evidence {
        let cause = outcome(&row)?;
        let result = match cause["status"].as_str() {
            Some("applied_in_code") => json!("applied"),
            Some("not_applied") => json!("not_applied"),
            Some("no_applied_check") => json!("unchecked"),
            Some("blocked" | "unproved") => json!({"blocked":bulk::disposition(cause)?}),
            _ => return Err("unknown applied evidence".into()),
        };
        if result != "applied" {
            failures.push(json!({"identity":id,"cause":cause}));
        }
        checks.push(json!({"identity":id,"outcome":result}));
    }
    Ok(json!({"revision":revision,"effect":{"recheck":checks},"failures":failures}))
}

pub(super) fn proofs(
    source: &mut FindingSource<'_>,
    db: &Connection,
    policy: Option<&Path>,
    revision: u64,
    commit: String,
    ids: Vec<String>,
) -> Result<Vec<Value>, Box<dyn Error>> {
    let policy = policy.map_or(PolicyInput::ErrorOnMissingFlag, |path| {
        PolicyInput::from(path.to_owned())
    });
    let proof = stage_times::during!(Stage::Selection, || FindingRequest::rename_proofs(
        source,
        db,
        ids,
        &policy,
        Some(commit),
    ))?;
    stage_times::during!(Stage::Reply, || checked_findings(
        serde_json::to_value(proof)?,
        &json!({"revision":revision})
    ))
}

fn checked_findings(mut reply: Value, revision: &Value) -> Result<Vec<Value>, Box<dyn Error>> {
    if &reply["observed"]["ledger_revision"] != revision {
        return Err(LedgerChanged("build checks").into());
    }
    match reply["findings"].take() {
        Value::Array(rows) => Ok(rows),
        _ => Err("missing build checks".into()),
    }
}

pub(super) fn outcome(row: &Value) -> Result<&Value, Box<dyn Error>> {
    let admission = &row["rename_admission"];
    match admission["status"].as_str() {
        Some("blocked" | "unproved") => Ok(admission),
        Some("admitted" | "non_local_reference_companion") => Ok(&row["rename_applied"]),
        _ => Err("unknown rename admission".into()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::LedgerChanged;
    use super::checked_findings;

    #[test]
    fn changed_revision_rejects_the_entire_batch() {
        let reply = json!({"observed":{"ledger_revision":2},"findings":[{"id":"a"},{"id":"b"}]});
        let result = checked_findings(reply, &json!(1));
        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.is::<LedgerChanged>())
        );
        assert_eq!(
            result.err().map(|error| error.to_string()).as_deref(),
            Some("ledger changed during build checks")
        );
    }
}
