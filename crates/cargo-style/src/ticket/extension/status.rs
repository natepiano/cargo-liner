//! Keep the first processing result and the latest complete split.

use std::path::Path;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::store::Reply;
use super::store::WriteError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Split {
    unit:        String,
    measured_at: String,
    ready:       i64,
    changed:     i64,
    structure:   i64,
    other:       i64,
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "tip-done" => {
            let tip: [String; 3] = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO processed_tips(tip,processed_at,reason) VALUES (?,?,?)
                 ON CONFLICT(tip) DO NOTHING",
                tip,
            )?;
        },
        "split" => {
            let row: Split = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO refill_results(unit,at,outcome,split_at,ready,changed,structure,other)
                 VALUES (?,'','',?,?,?,?,?) ON CONFLICT(unit) DO UPDATE SET
                 split_at=excluded.split_at,ready=excluded.ready,changed=excluded.changed,
                 structure=excluded.structure,other=excluded.other",
                params![
                    row.unit,
                    row.measured_at,
                    row.ready,
                    row.changed,
                    row.structure,
                    row.other
                ],
            )?;
        },
        _ => return Err(WriteError::Refused("unknown status operation".into())),
    }
    Ok(Reply::Applied)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SharedRead {
    Queued(String),
    Open { include_queued: bool },
    UnitOpen(String),
    Assigned(String),
    Files(String),
    LastIssued(String),
    Proposals,
    Origin(String),
    Issues(String),
    Merged(String),
    Waits,
    Pending,
    Seen(String),
    RunReferences(String),
    RequireSplitTable,
    UnitReport,
}

pub(super) fn read(db: &Connection, request: &str) -> Result<Value, WriteError> {
    let [selection]: [SharedRead; 1] = serde_json::from_str(request)?;
    match selection {
        SharedRead::UnitReport => unit_report(db),
        SharedRead::RunReferences(run) => run_references(db, &run),
        SharedRead::RequireSplitTable => {
            if !has_table(db, "refill_results")? {
                return Err(WriteError::Refused(
                    "ledger has no refill_results (schema below 25)".into(),
                ));
            }
            Ok(Value::Null)
        },
        SharedRead::Queued(unit) => tickets(db, "t.unit=? AND t.state='queued'", [unit]),
        SharedRead::Open { include_queued } => tickets(
            db,
            "t.state IN ('assigned','checkpointed') OR (? AND t.state='queued')",
            [include_queued],
        ),
        SharedRead::UnitOpen(unit) => tickets(
            db,
            "t.unit=? AND t.state IN ('assigned','checkpointed')",
            [unit],
        ),
        SharedRead::Proposals => tickets(db, "t.kind='proposal'", []),
        SharedRead::Assigned(unit) => {
            let ids = strings(
                db,
                "SELECT id FROM tickets WHERE unit=? AND state='assigned' ORDER BY created_at,id",
                [unit],
            )?;
            Ok(json!(ids))
        },
        SharedRead::Files(unit) => {
            let files = strings(
                db,
                "SELECT DISTINCT f.value FROM tickets t, json_each(t.files) f
                WHERE t.unit=? AND t.state IN ('assigned','checkpointed')",
                [unit],
            )?;
            Ok(json!(files))
        },
        SharedRead::LastIssued(unit) => {
            let kind = db.query_row("SELECT kind FROM tickets WHERE unit=?1 AND branch!='' AND id NOT IN (
                SELECT p.predecessor FROM ticket_predecessors p JOIN tickets s ON s.id=p.ticket
                WHERE s.unit=?1 AND s.branch!='') ORDER BY updated_at DESC, CAST(id AS INTEGER) DESC LIMIT 1",
                [unit], |row| row.get::<_,String>(0)).optional()?;
            Ok(json!(kind))
        },
        SharedRead::Origin(id) => origin(db, &id),
        SharedRead::Issues(id) => Ok(json!(issues(db, &id)?)),
        SharedRead::Merged(issue) => {
            let mut statement = db.prepare(
                "SELECT t.id,coalesce(p.proposal,t.proposal)
                FROM tickets t LEFT JOIN ticket_proposals p ON p.ticket=t.id
                WHERE t.kind='proposal' AND t.state='merged' ORDER BY t.id",
            )?;
            let mut rows = statement.query([])?;
            let mut ids = Vec::<String>::new();
            while let Some(row) = rows.next()? {
                let path: String = row.get(1)?;
                if !path.is_empty() && issue_path(&path) == issue {
                    let id = row.get::<_, String>(0)?;
                    if ids.last() != Some(&id) {
                        ids.push(id);
                    }
                }
            }
            Ok(json!(ids))
        },
        SharedRead::Waits => {
            let mut statement =
                db.prepare("SELECT unit,since,token FROM sync_waits ORDER BY since,unit")?;
            let waits = statement
                .query_map([], |row| {
                    Ok([row.get::<_, String>(0)?, row.get(1)?, row.get(2)?])
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(waits))
        },
        SharedRead::Pending => {
            let rows = strings(db,"SELECT json_object('checkpoint',checkpoint,'state',state,'merge_commit',merge_commit,
                'sent_to',sent_to,'created_at',created_at,'updated_at',updated_at) FROM handoffs
                WHERE state!='merged' ORDER BY created_at,checkpoint",[])?;
            Ok(json!(rows))
        },
        SharedRead::Seen(tip) => {
            let reason = db
                .query_row(
                    "SELECT reason FROM processed_tips WHERE tip=?",
                    [tip],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            Ok(json!(reason))
        },
    }
}

fn strings(
    db: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<String>, WriteError> {
    let mut statement = db.prepare_cached(sql)?;
    Ok(statement
        .query_map(params, |row| row.get(0))?
        .collect::<Result<_, _>>()?)
}

// Keep the stored JSON payloads intact. The caller decodes the ordered rows
// and restores the tuple fields without another trip to SQLite.
fn tickets(
    db: &Connection,
    filter: &str,
    params: impl rusqlite::Params,
) -> Result<Value, WriteError> {
    let sql = format!(
        r#"SELECT json_object(
        'id',t.id,'unit',t.unit,'kind',t.kind,'family',t.family,'rule',t.rule,'crate',t.crate,
        'files',json(t.files),'sites',json(t.sites),'rules',json(t.rules),'rule_blobs',json(t.rule_blobs),
        'state',t.state,'branch',t.branch,'checkpoint',t.checkpoint,'created_at',t.created_at,
        'updated_at',t.updated_at,'base',t.base,'proposal',t.proposal,'cells',json(t.cells),'finding_ids',json(t.finding_ids),
        'widened',json((SELECT json_group_array(json_object('path',path,'reason',reason,'widened_by',widened_by,'widened_at',widened_at))
            FROM (SELECT * FROM ticket_widened_paths WHERE ticket=t.id ORDER BY path))),
        'yielded',json((SELECT json_group_array(json_object('path',path,'yielded_at',recorded_at))
            FROM (SELECT path,recorded_at FROM ticket_yields WHERE ticket=t.id ORDER BY path))),
        'removed',json((SELECT json_group_array(json_object('rule',rule,'path',path,'commit',"commit",
            'state','removed by ticket ' || t.id || ' at ' || substr("commit",1,7)))
            FROM (SELECT j.rule,j.path,j."commit" FROM active_judgments j
                WHERE j.ticket=t.id AND j.verdict='removed' AND j.id=(
                    SELECT latest.id FROM active_judgments latest WHERE latest.ticket=j.ticket
                    AND latest.rule=j.rule AND latest.path=j.path ORDER BY latest.recorded_at DESC,latest.id DESC LIMIT 1)
                ORDER BY j.rule,j.path,j."commit"))))
        FROM tickets t WHERE {filter} ORDER BY t.created_at,t.id"#
    );
    Ok(json!(strings(db, &sql, params)?))
}

fn issues(db: &Connection, id: &str) -> Result<Vec<String>, WriteError> {
    let mut linked = strings(
        db,
        "SELECT proposal FROM ticket_proposals WHERE ticket=? ORDER BY proposal",
        [id],
    )?;
    if linked.is_empty() {
        let primary = db
            .query_row("SELECT proposal FROM tickets WHERE id=?", [id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
            .ok_or_else(|| WriteError::Refused(format!("unknown ticket {id}")))?;
        if !primary.is_empty() {
            linked.push(primary);
        }
    }
    Ok(linked)
}

// Match pathlib on POSIX, including the special double slash root.
fn issue_path(value: &str) -> String {
    let path = Path::new(value);
    let mut normalized = path
        .components()
        .filter(|part| !matches!(part, std::path::Component::CurDir))
        .collect::<std::path::PathBuf>();
    if normalized.as_os_str().is_empty() {
        normalized.push(".");
    }
    if value.starts_with("//") && !value.starts_with("///") {
        return format!("/{}", normalized.display());
    }
    normalized.display().to_string()
}

fn origin(db: &Connection, id: &str) -> Result<Value, WriteError> {
    let (kind, base, primary, unit, findings): (String, String, String, String, String) = db
        .query_row(
            "SELECT kind,base,proposal,unit,finding_ids FROM tickets WHERE id=?",
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| WriteError::Refused(format!("unknown ticket {id}")))?;
    if kind != "proposal" {
        return Ok(json!({"coverage":base}));
    }
    let paths = strings(
        db,
        "SELECT path FROM ticket_widened_paths WHERE ticket=? ORDER BY path",
        [id],
    )?;
    let others = issues(db, id)?
        .into_iter()
        .filter(|path| issue_path(path) != primary)
        .collect::<Vec<_>>();
    Ok(
        json!({"proposal":primary,"unit":unit,"findings":findings,"paths":paths,"base":base,"others":others}),
    )
}

fn has_table(db: &Connection, table: &str) -> Result<bool, WriteError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
        [table],
        |row| row.get(0),
    )?)
}

// A move must include every outstanding phase, even on older ledgers.
fn run_references(db: &Connection, run: &str) -> Result<Value, WriteError> {
    let mut sources = Vec::new();
    if has_table(db, "tickets")? {
        sources.push("SELECT id AS ticket,reservation_session_dir AS folder FROM tickets WHERE reservation_session_dir!=''");
    }
    if has_table(db, "ticket_publications")? {
        sources.push(
            "SELECT ticket,session_dir AS folder FROM ticket_publications WHERE session_dir!=''",
        );
    }
    if has_table(db, "pending_ticket_drops")? {
        sources.push("SELECT ticket,run AS folder FROM pending_ticket_drops");
        sources.push("SELECT ticket,phase_run AS folder FROM pending_ticket_drops");
    }
    if has_table(db, "ticket_berth_claims")? && has_table(db, "ticket_berth_claim_work")? {
        sources.push(
            "SELECT c.ticket,w.directory AS folder FROM ticket_berth_claims c
                      JOIN ticket_berth_claim_work w USING(reservation) WHERE c.released=0",
        );
    }
    if sources.is_empty() {
        return Ok(json!([]));
    }
    let sql = format!(
        "SELECT DISTINCT ticket FROM ({}) WHERE instr(folder || '/', ?1)=1 ORDER BY ticket",
        sources.join(" UNION ALL ")
    );
    Ok(json!(strings(db, &sql, [format!("{run}/")])?))
}

fn report_rows(db: &Connection, sql: &str) -> Result<Value, WriteError> {
    let mut statement = db.prepare(sql)?;
    let mut rows = statement.query([])?;
    let mut report = Vec::new();
    while let Some(row) = rows.next()? {
        report.push(serde_json::from_str::<Value>(&row.get::<_, String>(0)?)?);
    }
    Ok(Value::Array(report))
}

// Reports also read ledgers that predate split records and separate build times.
fn unit_report(db: &Connection) -> Result<Value, WriteError> {
    let mut report = json!({"tickets":[], "refills":[], "splits":[], "families":[]});
    let tickets = has_table(db, "tickets")?;
    if tickets {
        report["tickets"] = report_rows(db,
            "SELECT json_array(id,unit,kind,rule,crate,files,sites,rules,finding_ids,state)
             FROM (SELECT *, row_number() OVER (PARTITION BY unit ORDER BY created_at,id) AS position
                   FROM tickets WHERE state IN ('assigned','checkpointed'))
             WHERE position=1 ORDER BY created_at,id")?;
    }
    if has_table(db, "refill_results")? {
        report["refills"] = report_rows(
            db,
            "SELECT json_array(unit,at,outcome) FROM refill_results WHERE outcome!=''",
        )?;
        report["splits"] = report_rows(
            db,
            "SELECT json_array(unit,ready,changed,structure,other,split_at) FROM refill_results WHERE split_at!=''",
        )?;
    }
    let columns = strings(
        db,
        "SELECT name FROM pragma_table_info('held_findings')",
        [],
    )?;
    if columns.is_empty() {
        return Ok(report);
    }
    if tickets {
        report["families"] = report_rows(db, "SELECT json_array(id,family) FROM tickets")?;
    }
    let linked = columns.iter().any(|name| name == "build_ticket");
    let ticket = if linked { "h.build_ticket" } else { "''" };
    let built = if columns.iter().any(|name| name == "built_at") {
        "h.built_at"
    } else if linked && tickets {
        "coalesce((SELECT updated_at FROM tickets WHERE id=h.build_ticket AND state='merged'),h.updated_at)"
    } else {
        "h.updated_at"
    };
    report["findings"] = report_rows(
        db,
        &format!(
            "SELECT json_array(h.proposal,h.state,{ticket},{built},count(*)) FROM held_findings h
         WHERE h.state IN ('built','filed') GROUP BY h.proposal,h.state,{ticket},{built}"
        ),
    )?;
    Ok(report)
}
