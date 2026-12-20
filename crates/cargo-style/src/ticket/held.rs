//! Write held findings under the ledger transaction that checked the site.

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;

use super::publication;
use super::store::Reply;
use super::store::WriteError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hold {
    revision:    i64,
    identity:    String,
    ticket:      String,
    anchor:      String,
    path:        String,
    line:        i64,
    text:        String,
    recorded_at: String,
    change:      Judgment,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Judgment {
    TakeOver,
    New {
        rule:      String,
        rule_blob: String,
        kind:      String,
        before:    String,
        after:     String,
    },
}

pub(super) fn hold(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let request: Hold = serde_json::from_str(input)?;
    publication::check_revision(db, request.revision)?;
    let id = &request.identity;
    let ticket = &request.ticket;
    let now = &request.recorded_at;
    match request.change {
        Judgment::New {
            rule,
            rule_blob,
            kind,
            before,
            after,
        } => {
            db.execute(
                "INSERT INTO main.held_findings(finding_id,rule,path,line,text,kind,before,after,
                 rule_blob,ticket,state,proposal,created_at,updated_at,anchor_commit)
                 VALUES (?,?,?,?,?,?,?,?,?,?,'unfiled','',?,?,?)",
                params![
                    id,
                    rule,
                    request.path,
                    request.line,
                    request.text,
                    kind,
                    before,
                    after,
                    rule_blob,
                    ticket,
                    now,
                    now,
                    request.anchor
                ],
            )?;
        },
        Judgment::TakeOver if request.anchor.is_empty() => {
            db.execute(
                "UPDATE main.held_findings SET ticket=?,updated_at=?
                 WHERE finding_id=? AND state IN ('unfiled','filed') AND ticket!=?",
                [ticket, now, id, ticket],
            )?;
        },
        Judgment::TakeOver => {
            db.execute(
                "UPDATE main.held_findings SET ticket=?,anchor_commit=?,path=?,line=?,text=?,
                 followed_from='',followed_from_line=0,followed_at='',followed_from_commit='',updated_at=?
                 WHERE finding_id=? AND state IN ('unfiled','filed') AND ticket!=?",
                params![
                    ticket,
                    request.anchor,
                    request.path,
                    request.line,
                    request.text,
                    now,
                    id,
                    ticket
                ],
            )?;
        },
    }
    Ok(Reply::Applied)
}
