//! Replace ledger keys after the caller publishes the corresponding file references.

use std::collections::HashMap;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::publication;
use super::store::Reply;
use super::store::WriteError;
use std::cmp::Reverse;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Migration {
    revision:   i64,
    owners:     Vec<(String, String)>,
    identities: Vec<(String, String)>,
    batches:    Vec<(String, String)>,
    highest:    i64,
}

pub(super) fn migrate(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let plan: Migration = serde_json::from_str(input)?;
    publication::check_revision(db, plan.revision)?;
    let mut tables = db.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
    let mut columns = db.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
    for table in tables.query_map([], |row| row.get::<_, String>(0))? {
        let table = table?;
        for column in columns.query_map([&table], |row| row.get::<_, String>(0))? {
            let column = column?;
            let mapping = match (table.as_str(), column.as_str()) {
                ("tickets" | "sync_waits" | "rule_candidates", "unit") => &plan.owners,
                (_, "ticket" | "build_ticket" | "predecessor" | "successor")
                | ("tickets", "id")
                | ("bulk_workspace_tickets", "batch") => &plan.identities,
                _ => continue,
            };
            let quoted = table.replace('"', "\"\"");
            let mut update = db.prepare(&format!(
                r#"UPDATE "{quoted}" SET "{column}"=?1 WHERE "{column}"=?2"#
            ))?;
            for (old, new) in mapping {
                if old != new {
                    update.execute(params![new, old])?;
                }
            }
        }
    }
    for (ticket, batch) in plan.batches {
        db.execute(
            "UPDATE bulk_workspace_tickets SET batch=?1 WHERE ticket=?2 AND batch!=?1",
            params![batch, ticket],
        )?;
    }
    db.execute(
        "UPDATE ticket_counter SET value=max(value,?) WHERE id=1",
        [plan.highest],
    )?;
    for (old, new) in plan.identities {
        db.execute(
            "UPDATE held_findings SET waived_by=? WHERE waived_by=? AND waive_provenance='unit'",
            params![new, old],
        )?;
    }
    Ok(Reply::Applied)
}

fn tickets(db: &Connection) -> Result<Vec<(String, String)>, WriteError> {
    let mut statement = db.prepare("SELECT id,unit FROM tickets ORDER BY created_at,id")?;
    Ok(statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?)
}

fn references(db: &Connection) -> Result<Vec<(String, bool)>, WriteError> {
    let mut statement=db.prepare("SELECT t.unit,count(*)=count(b.ticket) FROM tickets t LEFT JOIN ticket_batch_owners b ON b.ticket=t.id GROUP BY t.unit")?;
    let mut rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen = rows
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<HashSet<_>>();
    for table in ["sync_waits", "rule_candidates"] {
        let mut query = db.prepare(&format!("SELECT DISTINCT unit FROM {table}"))?;
        for name in query.query_map([], |row| row.get::<_, String>(0))? {
            let name = name?;
            if seen.insert(name.clone()) {
                rows.push((name, false));
            }
        }
    }
    Ok(rows)
}

fn plan(db: &Connection, request: &str) -> Result<Value, WriteError> {
    let [owners]: [HashMap<String, String>; 1] = serde_json::from_str(request)?;
    let rows = tickets(db)?;
    let (counter, revision): (i64, i64) = db.query_row(
        "SELECT c.value,r.revision FROM ticket_counter c,ledger_revision r WHERE c.id=1 AND r.id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut highest = counter.max(0).to_string();
    let mut legacy = Vec::new();
    for (id, _) in &rows {
        if !id.is_empty() && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit()) {
            if (id.len(), id) > (highest.len(), &highest) {
                highest.clone_from(id);
            }
        } else {
            legacy.push(id);
        }
    }
    let mut identities = Vec::new();
    for id in legacy {
        // A reference can contain more digits than the SQLite counter accepts.
        let prefix = highest.trim_end_matches('9');
        let zeros = highest.len() - prefix.len();
        highest = match prefix.as_bytes().split_last() {
            Some((&digit, rest)) => format!("{}{}", &prefix[..rest.len()], char::from(digit + 1)),
            None => "1".to_owned(),
        };
        highest.push_str(&"0".repeat(zeros));
        identities.push((id, highest.clone()));
    }
    let replacements: HashMap<_, _> = identities
        .iter()
        .map(|(old, new)| (old.as_str(), new.as_str()))
        .collect();
    let mut statement = db.prepare("SELECT ticket,batch FROM bulk_workspace_tickets")?;
    let mut groups = Vec::<(String, Vec<String>)>::new();
    let mut indices = HashMap::new();
    for pair in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (ticket, batch) = pair?;
        let index = *indices.entry(batch.clone()).or_insert_with(|| {
            groups.push((batch, Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push(
            replacements
                .get(ticket.as_str())
                .copied()
                .unwrap_or(&ticket)
                .to_owned(),
        );
    }
    let mut changed = !identities.is_empty() || owners.iter().any(|(old, new)| old != new);
    let mut batches = Vec::new();
    for (batch, members) in &groups {
        if let Some(first) = members.iter().min() {
            changed |= batch != first;
            batches.extend(members.iter().map(|ticket| (ticket, first)));
        }
    }
    let mut reservations = Vec::new();
    if !identities.is_empty() {
        let mut phases = db.prepare("SELECT DISTINCT reservation_session_dir,reservation_phase FROM tickets WHERE reservation_session_dir!=''")?;
        for row in phases.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            reservations.push(row?);
        }
    }
    Ok(json!([
        changed,
        identities,
        batches,
        highest,
        rows,
        revision,
        reservations
    ]))
}

#[derive(Deserialize)]
struct StaffMember {
    id:      String,
    session: String,
    name:    String,
    kind:    String,
    legacy:  bool,
}

fn migration_owners(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let [members]: [Vec<StaffMember>; 1] = serde_json::from_str(input)?;
    let mut ids = HashMap::new();
    let mut sessions = HashMap::new();
    let mut names = HashMap::new();
    for row in &members {
        if !row.legacy {
            ids.insert(row.id.as_str(), row);
            sessions.entry(row.session.as_str()).or_insert(row);
        }
        if matches!(row.kind.as_str(), "unit" | "test_unit") {
            names
                .entry((row.name.as_str(), row.kind.as_str()))
                .or_insert_with(Vec::new)
                .push(row);
        }
    }
    let mut owners = Vec::new();
    for (reference, bulk) in references(db)? {
        let key = reference.as_str();
        let fixed = ids.get(key).or_else(|| sessions.get(key));
        let selected = if let Some(row) = fixed {
            *row
        } else {
            let matches = names
                .get(&(key, "unit"))
                .or_else(|| names.get(&(key, "test_unit")));
            match matches.map(Vec::as_slice).unwrap_or_default() {
                [row] => *row,
                [] if bulk => {
                    owners.push(json!([key, "bulk", key]));
                    continue;
                },
                [] => {
                    owners.push(json!([key, "missing", key]));
                    continue;
                },
                _ => {
                    owners.push(json!([key, "ambiguous", key]));
                    continue;
                },
            }
        };
        let kind = if matches!(selected.kind.as_str(), "unit" | "showrunner") {
            "owner"
        } else {
            "unavailable"
        };
        owners.push(json!([
            key,
            kind,
            if kind == "owner" {
                selected.id.as_str()
            } else {
                key
            }
        ]));
    }
    Ok(json!(owners))
}

pub(super) fn decide(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        "decide-staff-owners" => migration_owners(db, input),
        "decide-staff-sources" => {
            let (legacy, explicit, owners): (bool, bool, Vec<String>) =
                serde_json::from_str(input)?;
            let mut targets = owners;
            if !legacy || explicit {
                targets.clear();
            }
            targets.sort();
            targets.dedup();
            Ok(json!([legacy, targets]))
        },
        "decide-staff-kind" => {
            let [kind]: [String; 1] = serde_json::from_str(input)?;
            Ok(json!(if kind == "showrunner" {
                "production"
            } else {
                "unit"
            }))
        },
        "decide-staff-location" => {
            let [name, local, machine, problem]: [String; 4] = serde_json::from_str(input)?;
            if !machine.is_empty() && machine != local {
                return Err(WriteError::Refused(format!(
                    "{name}: migrate references on {machine}"
                )));
            }
            if !problem.is_empty() {
                return Err(WriteError::Refused(format!(
                    "{name}: migration references unavailable: {problem}"
                )));
            }
            Ok(Value::Null)
        },
        "decide-staff-reference" => rewrite_reference(input),
        "decide-staff-ownership" => {
            let [before, now]: [HashMap<String, String>; 2] = serde_json::from_str(input)?;
            if before != now {
                return Err(WriteError::Refused(
                    "staff ownership changed; rerun the migration".into(),
                ));
            }
            Ok(Value::Null)
        },
        "decide-staff-target" => {
            let (path, content, existing, renamed): (String, String, Option<String>, bool) =
                serde_json::from_str(input)?;
            if renamed && existing.as_ref().is_some_and(|old| old != &content) {
                return Err(WriteError::Refused(format!(
                    "{path}: migration target has different content"
                )));
            }
            Ok(json!(existing.as_ref() != Some(&content)))
        },
        "decide-staff-plan" => plan(db, input),
        "decide-staff-bulk" => {
            let (common, candidates): (String, Vec<(String, String, String)>) =
                serde_json::from_str(input)?;
            let mut holders = candidates
                .iter()
                .filter(|(_, kind, root)| kind == "style" && root == &common);
            match (holders.next(), holders.next()) {
                (Some((id, _, _)), None) => Ok(json!(id)),
                _ => Err(WriteError::Refused(
                    "the style production's showrunner ownership is unavailable or ambiguous"
                        .into(),
                )),
            }
        },
        "decide-staff-current" => {
            let [before]: [Vec<(String, String)>; 1] = serde_json::from_str(input)?;
            if before != tickets(db)? {
                return Err(WriteError::Refused(
                    "tickets changed; rerun the migration".into(),
                ));
            }
            Ok(Value::Null)
        },

        _ => Err(WriteError::Refused("unknown staff decision".into())),
    }
}

// A ticket name cannot start or end inside another word or a hyphenated name.
fn rewrite_reference(input: &str) -> Result<Value, WriteError> {
    let (ids, original, review, stem): (HashMap<String, String>, String, bool, String) =
        serde_json::from_str(input)?;
    let mut keys = ids.keys().collect::<Vec<_>>();
    keys.sort_by_key(|key| Reverse(key.len()));
    let mut content = String::new();
    let mut start = 0;
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    for (index, _) in original.char_indices() {
        if index < start || original[..index].chars().next_back().is_some_and(word) {
            continue;
        }
        if let Some(key) = keys.iter().copied().find(|key| {
            original[index..]
                .strip_prefix(key.as_str())
                .is_some_and(|tail| !tail.chars().next().is_some_and(word))
        }) {
            content.push_str(&original[start..index]);
            content.push_str(&ids[key]);
            start = index + key.len();
        }
    }
    content.push_str(&original[start..]);
    let target = if review {
        ids.get(&stem).unwrap_or(&stem)
    } else {
        &stem
    };
    Ok(json!([
        content != original || target != &stem,
        content,
        target
    ]))
}
