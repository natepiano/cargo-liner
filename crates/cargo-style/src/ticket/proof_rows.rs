//! The extension and the reader use the same column order for a proof.

use std::error::Error;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::merge;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Evidence {
    Revision,
    Sync,
    Findings,
    YieldFindings,
    Tickets,
    Companions,
    Needs,
    Refusals,
    Publications,
    Proposals,
    Judgments,
    RuleWithdrawals,
    FoldWithdrawals,
}

impl Evidence {
    pub(super) const fn columns(&self) -> (&'static str, &'static str) {
        match self {
            Self::Revision => ("ledger_revision", "id,revision"),
            Self::Sync => ("sync", "id,tip,style_branch"),
            Self::YieldFindings => ("held_findings", "finding_id,path,kind,after"),
            Self::Findings => (
                "held_findings",
                "finding_id,path,line,text,kind,before,after,rule,rule_blob,ticket,build_ticket,state,proposal,anchor_commit,followed_at,followed_from,followed_from_line,followed_from_commit,created_at,updated_at,withdrawn_by,duplicate_of,declaration_gone_at",
            ),
            Self::Tickets => (
                "tickets",
                "id,kind,state,base,branch,checkpoint,rules,finding_ids,files,proposal",
            ),
            Self::Companions => ("bulk_workspace_tickets", "ticket,batch"),
            Self::Needs => ("finding_needs", "finding_id,path"),
            Self::Refusals => ("bulk_refusals", "ticket,finding_id,reason,at"),
            Self::Publications => ("ticket_publications", "ticket"),
            Self::Proposals => ("ticket_proposals", "ticket,proposal"),
            Self::RuleWithdrawals => ("rule_body_withdrawals", "finding_id,rule_blob"),
            Self::FoldWithdrawals => ("fold_withdrawals", "finding_id,unfolded_at"),
            Self::Judgments => (
                "active_judgments",
                "id,rule,path,ticket,recorded_at,rule_blob,input_fingerprint,\"commit\",verdict,input_scope,declared_scope,read_files",
            ),
        }
    }
}

// Keep each result as one JSON array across the Python boundary.
#[derive(Serialize, Deserialize)]
pub(super) struct ProofRows {
    pub(super) evidence: Evidence,
    pub(super) rows:     String,
}

pub(super) fn share(
    db: &Connection,
    mut ids: Vec<String>,
    revision: u64,
) -> Result<Value, Box<dyn Error>> {
    ids.sort();
    ids.dedup();
    let members = serde_json::to_string(&ids)?;
    let missing: Option<String> = db.query_row(
        "SELECT value FROM json_each(?) WHERE NOT EXISTS(SELECT 1 FROM tickets WHERE id=value) LIMIT 1",
        [&members],
        |row| row.get(0),
    ).optional()?;
    if let Some(id) = missing {
        return Err(format!("unknown ticket {id}").into());
    }
    let matching = match ids.first() {
        None => true,
        Some(batch) => merge::shared(
            db,
            batch,
            &members,
            ids.len(),
            "workspace proof requires one rule, base, branch and checkpoint on same-family names or values proposal tickets",
        )?,
    };
    Ok(json!({"revision":revision,"members":ids,"status":if matching{"matching"}else{"ready"}}))
}
