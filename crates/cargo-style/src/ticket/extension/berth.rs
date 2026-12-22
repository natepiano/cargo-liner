//! Save reservation progress. The caller supplies staff and phase facts and runs Berth.

use std::collections::HashMap;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params_from_iter;
use rusqlite::types::ValueRef;
use serde_json::Value;
use serde_json::json;

use super::schema::has_table;
use super::store::Reply;
use super::store::WriteError;
use super::store::WriteError::Refused;

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    let sql = match action {
        "berth-drops-table" => {
            "CREATE TABLE IF NOT EXISTS pending_ticket_drops (ticket TEXT PRIMARY KEY REFERENCES \
             tickets(id), run TEXT NOT NULL, phase_run TEXT NOT NULL DEFAULT '', phase TEXT NOT \
             NULL DEFAULT '')"
        },
        "berth-queue-drop" => "INSERT OR IGNORE INTO pending_ticket_drops(ticket,run) VALUES (?,?)",
        "berth-pending-phase" => {
            "UPDATE pending_ticket_drops SET phase_run=?,phase=? WHERE ticket=?"
        },
        "berth-drop-claim" => {
            "UPDATE ticket_berth_claims SET released=1 WHERE reservation=? AND ticket=?"
        },
        "berth-finish-drop" => "DELETE FROM pending_ticket_drops WHERE ticket=?",
        "berth-finish-phase" => {
            "UPDATE pending_ticket_drops SET phase_run='',phase='' WHERE ticket=?"
        },
        "berth-claims-table" => {
            "CREATE TABLE IF NOT EXISTS ticket_berth_claims (reservation TEXT PRIMARY KEY, \
             ticket TEXT NOT NULL REFERENCES tickets(id), worktree TEXT NOT NULL, released \
             INTEGER NOT NULL DEFAULT 0 CHECK(released IN (0,1)))"
        },
        "berth-claims-index" => {
            "CREATE INDEX IF NOT EXISTS pending_ticket_berth_claims ON \
             ticket_berth_claims(ticket) WHERE released=0"
        },
        "berth-save-claim" => {
            "INSERT INTO ticket_berth_claims(reservation,ticket,worktree) VALUES (?,?,?)"
        },
        "berth-work-table" => {
            "CREATE TABLE IF NOT EXISTS ticket_berth_claim_work (reservation TEXT PRIMARY KEY \
             REFERENCES ticket_berth_claims(reservation), directory TEXT NOT NULL, work_name \
             TEXT NOT NULL)"
        },
        "berth-save-work" => "INSERT OR IGNORE INTO ticket_berth_claim_work VALUES (?,?,?)",
        "berth-worktrees-table" => {
            "CREATE TABLE IF NOT EXISTS ticket_berth_worktrees (ticket TEXT PRIMARY KEY \
             REFERENCES tickets(id), worktree TEXT NOT NULL)"
        },
        "berth-save-worktree" => {
            "INSERT INTO ticket_berth_worktrees VALUES (?,?) ON CONFLICT(ticket) DO NOTHING"
        },
        "berth-releases-table" => {
            "CREATE TABLE IF NOT EXISTS ticket_berth_releases (reservation TEXT PRIMARY KEY, \
             ticket TEXT NOT NULL REFERENCES tickets(id), worktree TEXT NOT NULL)"
        },
        "berth-save-release" => "INSERT OR IGNORE INTO ticket_berth_releases VALUES (?,?,?)",
        "berth-release-claim" => "UPDATE ticket_berth_claims SET released=1 WHERE reservation=?",
        "berth-clear-phase" => {
            "UPDATE tickets SET reservation_session_dir='',reservation_phase='' WHERE id=? AND \
             reservation_session_dir=? AND reservation_phase=?"
        },
        "berth-finish-release" => "DELETE FROM ticket_berth_releases WHERE reservation=?",
        _ => return Err(WriteError::Refused("unknown reservation operation".into())),
    };
    let values: Vec<String> = serde_json::from_str(input)?;
    db.execute(sql, params_from_iter(values))?;
    Ok(Reply::Applied)
}

fn rows(db: &Connection, sql: &str, id: &str) -> Result<Value, WriteError> {
    let mut query = db.prepare(sql)?;
    let mut found = Vec::new();
    for row in query.query_map([id], |row| row.get::<_, String>(0))? {
        found.push(serde_json::from_str(&row?)?);
    }
    Ok(Value::Array(found))
}

pub(super) fn decide(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        name if name.starts_with("decide-claim-release-") => release_plan(name, input),
        "decide-claim-id" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            Ok(json!(valid_claim_id(&id)))
        },
        "decide-claim-owner" => {
            let [id, owner]: [String; 2] = serde_json::from_str(input)?;
            let unit = db
                .query_row("SELECT unit FROM tickets WHERE id=?", [&id], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?
                .ok_or_else(|| Refused(format!("unknown ticket {id}")))?;
            if unit != owner {
                return Err(Refused(format!("ticket {id} belongs to another unit")));
            }
            Ok(Value::Null)
        },
        "decide-claim-repository" => {
            let [id, root, repo]: [String; 3] = serde_json::from_str(input)?;
            if root != repo {
                return Err(Refused(format!(
                    "ticket {id}: Berth claim needs a worktree in this repository"
                )));
            }
            Ok(Value::Null)
        },
        "decide-claim-branch" => {
            let (branch, refs): (String, Vec<(String, String)>) = serde_json::from_str(input)?;
            let path = refs
                .into_iter()
                .find(|(name, path)| *name == branch && !path.is_empty());
            Ok(json!(path.map(|(_, path)| path)))
        },
        "decide-claim-staff-tree" => {
            let (legacy, present, removed): (bool, String, String) = serde_json::from_str(input)?;
            Ok(json!(if legacy && present.is_empty() {
                removed
            } else {
                present
            }))
        },
        name if name.starts_with("decide-claim-drop-") => drop_phase(name, input),
        "decide-claim-reference" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            let reference = db.query_row(
                "SELECT reservation_session_dir,reservation_phase FROM tickets WHERE id=?",
                [id],
                |row| Ok([row.get::<_, String>(0)?, row.get(1)?]),
            )?;
            Ok(json!(reference))
        },
        "decide-claim-holder" => {
            let [ticket]: [String; 1] = serde_json::from_str(input)?;
            if !has_table(db, "ticket_berth_worktrees")? {
                return Ok(Value::Null);
            }
            let path = db
                .query_row(
                    "SELECT worktree FROM ticket_berth_worktrees WHERE ticket=?",
                    [ticket],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            Ok(json!(path))
        },
        "decide-claim-save" => {
            let [id, reservation, root, expected]: [String; 4] = serde_json::from_str(input)?;
            let previous = db
                .query_row(
                    "SELECT ticket,worktree FROM ticket_berth_claims WHERE reservation=?",
                    [&reservation],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            if let Some((owner, path)) = previous {
                if owner != id || path != root {
                    return Err(Refused(format!(
                        "reservation {reservation} already belongs to ticket {owner} in {path}"
                    )));
                }
                return Ok(json!(false));
            }
            let state: String =
                db.query_row("SELECT state FROM tickets WHERE id=?", [&id], |row| {
                    row.get(0)
                })?;
            if state != expected {
                return Err(Refused(format!(
                    "ticket {id}: cannot record a berth claim in state {state}"
                )));
            }
            Ok(json!(true))
        },
        "decide-claim-work" => {
            let [reservation, directory, name]: [String; 3] = serde_json::from_str(input)?;
            if !db.query_row("SELECT EXISTS(SELECT 1 FROM ticket_berth_claim_work WHERE reservation=? AND directory=? AND work_name=?)",
                    [&reservation,&directory,&name],|row|row.get::<_,bool>(0))? {
                return Err(Refused(format!("reservation {reservation} already belongs to another phase instance")));
            }
            Ok(Value::Null)
        },
        "decide-claim-phase" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            let (state,run,phase):(String,String,String)=db.query_row(
                "SELECT state,reservation_session_dir,reservation_phase FROM tickets WHERE id=?",[&id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))
                .optional()?.ok_or_else(||Refused(format!("unknown ticket {id}")))?;
            if run.is_empty() {
                return Ok(Value::Null);
            }
            if !matches!(state.as_str(), "merged" | "dropped") {
                return Err(Refused(format!(
                    "{id}: its reservation is released at ticket merge, not in state {state}"
                )));
            }
            Ok(json!([run, phase]))
        },
        "decide-claim-drop" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            let pending = db.query_row(
                "SELECT run,phase_run,phase FROM pending_ticket_drops WHERE ticket=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )?;
            Ok(json!(pending))
        },
        "decide-claim-live" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            let sql = if has_table(db, "ticket_berth_worktrees")? {
                "SELECT DISTINCT json_array(t.unit,w.worktree) FROM tickets t LEFT JOIN ticket_berth_worktrees w ON w.ticket=t.id
                 WHERE t.id<>? AND t.state IN ('assigned','checkpointed')"
            } else {
                "SELECT DISTINCT json_array(unit,NULL) FROM tickets WHERE id<>? AND state IN ('assigned','checkpointed')"
            };
            rows(db, sql, &id)
        },
        "decide-claim-exclusions" => {
            let mut query=db.prepare("SELECT ticket,session_dir,phase,max(publishing) FROM (
                SELECT id AS ticket,reservation_session_dir AS session_dir,reservation_phase AS phase,0 AS publishing
                FROM tickets WHERE reservation_session_dir!='' OR reservation_phase!=''
                UNION ALL SELECT ticket,session_dir,phase,1 FROM ticket_publications WHERE session_dir!='' OR phase!=''
                ) GROUP BY ticket,session_dir,phase")?;
            let phases = query
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, bool>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(phases))
        },
        "decide-claim-exact" => {
            if !has_table(db, "ticket_berth_claims")? {
                return Ok(json!([]));
            }
            let mut query=db.prepare("SELECT c.reservation,c.worktree,t.state FROM ticket_berth_claims c LEFT JOIN tickets t ON t.id=c.ticket
                WHERE c.released=0 OR t.state IS NULL OR t.state NOT IN ('merged','dropped')")?;
            let claims = query
                .query_map([], |r| {
                    Ok((
                        // Keep a blob distinct from text, even if its bytes spell a valid claim
                        // ID.
                        match r.get_ref(0)? {
                            ValueRef::Blob(bytes) => json!(bytes),
                            ValueRef::Null => Value::Null,
                            _ => Value::String(r.get(0)?),
                        },
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(claims))
        },
        "decide-claim-merged" | "decide-claim-dropped" => {
            if !has_table(db, "ticket_berth_claims")? {
                return Ok(json!([]));
            }
            let [id]: [String; 1] = serde_json::from_str(input)?;
            let (work, join) = if has_table(db, "ticket_berth_claim_work")? {
                (
                    "COALESCE(w.directory,''),COALESCE(w.work_name,'')",
                    "LEFT JOIN ticket_berth_claim_work w ON w.reservation=c.reservation",
                )
            } else {
                ("'',''", "")
            };
            let sql = if action == "decide-claim-dropped" {
                format!("SELECT json_array(c.reservation,c.worktree,{work}) FROM ticket_berth_claims c {join}
                  WHERE c.ticket=? AND c.released=0")
            } else {
                format!("SELECT json_array(c.ticket,c.reservation,c.worktree,t.reservation_session_dir,t.reservation_phase,{work})
                  FROM ticket_berth_claims c JOIN tickets t ON t.id=c.ticket {join}
                  WHERE t.state='merged' AND c.released=0 AND (?1='' OR c.ticket=?1) ORDER BY c.ticket,c.reservation")
            };
            rows(db, &sql, &id)
        },
        "decide-claim-sessions" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            rows(db,"SELECT json_array(id) FROM tickets WHERE state='merged' AND reservation_session_dir!=''
                 AND (?1='' OR id=?1) ORDER BY id",&id)
        },
        "decide-claim-holders" => {
            if !has_table(db, "ticket_berth_releases")? {
                return Ok(json!([]));
            }
            let [id]: [String; 1] = serde_json::from_str(input)?;
            rows(db,"SELECT json_array(r.ticket,r.reservation,r.worktree,t.unit) FROM ticket_berth_releases r
             JOIN tickets t ON t.id=r.ticket WHERE t.state='merged' AND (?1='' OR r.ticket=?1)
             ORDER BY r.ticket,r.reservation",&id)
        },
        "decide-claim-current" => {
            let [reservation, id]: [String; 2] = serde_json::from_str(input)?;
            let current=db.query_row("SELECT r.worktree,t.unit FROM ticket_berth_releases r JOIN tickets t ON t.id=r.ticket
                WHERE r.reservation=? AND r.ticket=? AND t.state='merged'",[reservation,id],
                |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
            let Some((worktree, unit)) = current else {
                return Ok(Value::Null);
            };
            let mut query =
                db.prepare("SELECT reservation FROM ticket_berth_releases WHERE worktree=?")?;
            let claims = query
                .query_map([&worktree], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!([worktree, unit, claims]))
        },
        _ => Err(Refused("unknown claim decision".into())),
    }
}

fn drop_phase(action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        "decide-claim-drop-queue" => {
            let [branch]: [String; 1] = serde_json::from_str(input)?;
            Ok(json!(!branch.is_empty()))
        },
        "decide-claim-drop-runs" => {
            let (saved, pending, phase, mut runs): (String, String, String, Vec<String>) =
                serde_json::from_str(input)?;
            if !saved.is_empty() {
                runs.push(saved);
            }
            let retry = (!phase.is_empty()).then_some((pending, phase));
            Ok(json!([runs, retry]))
        },
        "decide-claim-drop-checkpoint" => {
            let [session, phase]: [String; 2] = serde_json::from_str(input)?;
            Ok(json!([
                !session.is_empty() && !phase.is_empty(),
                !session.is_empty() || !phase.is_empty()
            ]))
        },
        "decide-claim-drop-phases" => {
            let (id, unit, run, owner, phases, retry): (
                String,
                String,
                String,
                Value,
                Vec<Value>,
                Option<String>,
            ) = serde_json::from_str(input)?;
            if let Some(phase) = retry {
                if owner != unit
                    || phases
                        .iter()
                        .any(|row| row["id"] == phase && row["title"] != id)
                {
                    return Err(Refused(format!(
                        "ticket {id}: cannot confirm the owner of phase {phase} in {run}"
                    )));
                }
                return Ok(Value::Null);
            }
            if owner != unit {
                return Err(Refused(format!(
                    "ticket {id}: cannot confirm the phase owner in {run}"
                )));
            }
            // Preserve recorder order. Earlier drops must survive a later malformed phase.
            let ids = phases
                .iter()
                .filter(|row| row["title"] == id)
                .map(|row| row["id"].as_str().unwrap_or_default())
                .collect::<Vec<_>>();
            Ok(json!(ids))
        },
        "decide-claim-drop-id" => {
            let [id, run, phase]: [String; 3] = serde_json::from_str(input)?;
            if phase.is_empty() {
                return Err(Refused(format!("ticket {id}: missing phase ID in {run}")));
            }
            Ok(json!(phase))
        },
        "decide-claim-drop-recover" => {
            let (claim, saved): (Option<String>, Vec<(String, String)>) =
                serde_json::from_str(input)?;
            Ok(json!(claim.filter(|name| {
                !name.is_empty()
                    && !saved
                        .iter()
                        .any(|(id, folder)| id == name && !folder.is_empty())
            })))
        },
        "decide-claim-drop-open" => {
            let (id, directory, name, phases): (String, String, String, Vec<String>) =
                serde_json::from_str(input)?;
            if phases.contains(&name) {
                return Err(Refused(format!(
                    "ticket {id}: phase {directory} is still open"
                )));
            }
            Ok(Value::Null)
        },
        "decide-claim-drop-release" => {
            let (held, line): (bool, String) = serde_json::from_str(input)?;
            if held {
                return Err(Refused(format!("{line}. Retry ticket drop.")));
            }
            Ok(Value::Null)
        },
        _ => Err(Refused("unknown phase drop decision".into())),
    }
}

// The caller resolves paths in recorder order. A missing peer can block a release,
// but it must not mask an earlier live holder or a board with no claims.
fn release_plan(action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        "decide-claim-release-confirmed" => {
            let [held]: [bool; 1] = serde_json::from_str(input)?;
            Ok(json!(if held { "retry" } else { "finish" }))
        },
        "decide-claim-release-peer" => {
            let (unit, owner, path): (String, String, Option<String>) =
                serde_json::from_str(input)?;
            Ok(json!(match path {
                Some(_) => "recorded",
                None if owner == unit => "live",
                None => "legacy",
            }))
        },
        "decide-claim-release-match" => {
            let (checkout, holder): (Option<String>, String) = serde_json::from_str(input)?;
            let checkout = checkout
                .ok_or_else(|| Refused("the live ticket has no recorded holder worktree".into()))?;
            Ok(json!(checkout == holder))
        },
        "decide-claim-release-reference" => {
            let [session, phase]: [String; 2] = serde_json::from_str(input)?;
            if !std::path::Path::new(&session).is_absolute() || phase.is_empty() {
                return Err(Refused(
                    "the phase reference needs a run path and a phase".into(),
                ));
            }
            Ok(Value::Null)
        },
        "decide-claim-release-ticket" => {
            let (reservation, state): (String, Option<String>) = serde_json::from_str(input)?;
            if state.is_none() {
                return Err(Refused(format!(
                    "saved Berth claim {reservation} has no ticket"
                )));
            }
            Ok(Value::Null)
        },
        "decide-claim-release-exact" => {
            let (reservation, holder, saved): (String, String, Option<String>) =
                serde_json::from_str(input)?;
            if saved.is_some_and(|path| path != holder) {
                return Err(Refused(format!(
                    "the saved claim and phase record disagree about the holder of {reservation}"
                )));
            }
            Ok(Value::Null)
        },
        "decide-claim-release-exclusions" => {
            let (worktree, candidates, holders, mut named): (
                String,
                Vec<String>,
                HashMap<String, String>,
                Vec<String>,
            ) = serde_json::from_str(input)?;
            for reservation in candidates {
                if holders
                    .get(&reservation)
                    .is_some_and(|path| path != &worktree)
                {
                    return Err(Refused(format!(
                        "the holder release and phase or ticket record disagree about the holder of {reservation}"
                    )));
                }
            }
            named.extend(holders.into_keys());
            Ok(json!(named))
        },
        "decide-claim-release-root" => {
            let [tree, common, repo]: [String; 3] = serde_json::from_str(input)?;
            if common != repo {
                return Err(Refused(format!("{tree}: the holder changed repositories")));
            }
            Ok(Value::Null)
        },
        "decide-claim-release-board" => {
            let (configured, claims): (bool, Vec<(String, String)>) = serde_json::from_str(input)?;
            if !configured {
                return Err(Refused(
                    "the Berth journal exists but the repository is unconfigured".into(),
                ));
            }
            Ok(json!(
                claims
                    .into_iter()
                    .map(|(id, state)| {
                        if !valid_claim_id(&id) {
                            "invalid"
                        } else if matches!(state.as_str(), "active" | "outstanding") {
                            "resolve"
                        } else {
                            "skip"
                        }
                    })
                    .collect::<Vec<_>>()
            ))
        },
        "decide-claim-release-group" => {
            let (tree, claims): (String, Vec<(String, Option<String>)>) =
                serde_json::from_str(input)?;
            Ok(json!(
                claims
                    .into_iter()
                    .filter_map(|(id, path)| (path.as_ref() == Some(&tree)).then_some(id))
                    .collect::<Vec<_>>()
            ))
        },
        "decide-claim-release-save" => {
            let (claims, excluded): (Vec<String>, HashSet<String>) = serde_json::from_str(input)?;
            Ok(json!(
                claims
                    .into_iter()
                    .filter(|id| !excluded.contains(id))
                    .collect::<Vec<_>>()
            ))
        },
        "decide-claim-release-current" => {
            let [current, expected]: [[String; 2]; 2] = serde_json::from_str(input)?;
            if current != expected {
                return Err(Refused(
                    "the saved holder changed during the release check".into(),
                ));
            }
            Ok(Value::Null)
        },
        "decide-claim-release-path" => {
            let [saved, current]: [String; 2] = serde_json::from_str(input)?;
            if saved != current {
                return Err(Refused(format!("{saved}: the saved holder path changed")));
            }
            Ok(Value::Null)
        },
        "decide-claim-release-next" => {
            let (live, id, excluded): (bool, String, Vec<String>) = serde_json::from_str(input)?;
            Ok(json!(if live {
                "retain"
            } else if excluded.contains(&id) {
                "phase"
            } else {
                "release"
            }))
        },
        "decide-claim-release-folder" => {
            let [directory, session]: [String; 2] = serde_json::from_str(input)?;
            Ok(json!(directory.is_empty() && !session.is_empty()))
        },
        "decide-claim-release-clear" => {
            let (cleared, directory, checkpoint): (bool, String, String) =
                serde_json::from_str(input)?;
            Ok(json!(
                cleared && !checkpoint.is_empty() && directory == checkpoint
            ))
        },
        "decide-claim-release-worktree" => {
            let [tree, common, repo]: [String; 3] = serde_json::from_str(input)?;
            Ok(json!(
                std::path::Path::new(&tree).is_absolute() && common == repo
            ))
        },
        "decide-claim-release-retry" => {
            let [state]: [String; 1] = serde_json::from_str(input)?;
            Ok(json!(matches!(
                state.as_str(),
                "released_after_checkpoint"
                    | "released_without_checkpoint"
                    | "integration_verified_without_checkpoint"
            )))
        },
        _ => Err(Refused("unknown holder release decision".into())),
    }
}

// Berth writes canonical, lower-case UUIDv7 identifiers.
fn valid_claim_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte == b'7',
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}
