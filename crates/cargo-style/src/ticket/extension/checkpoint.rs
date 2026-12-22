//! Select checkpoint evidence on the connection that holds the ticket lock.

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::store::WriteError;
use super::store::WriteError::Refused;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Request {
    Arrived(String, String, [String; 2]),
    Probe(String, String, [String; 2]),
    Base(String, String, String, bool),
    Publication(String, String, String, [String; 2]),
    Published(String),
    Source(String, String),
    Missing(String),
    Require(String, Vec<(String, String)>),
    Latest(String),
    Removals(Vec<[String; 2]>),
    BindingStart(String, Vec<String>),
    Bindings(Vec<String>),
}

impl Request {
    pub(super) fn read(self, db: &Connection) -> Result<Value, WriteError> {
        match self {
            Self::Published(state) => Ok(json!(state == "checkpointed")),
            Self::Source(expected, current) => {
                if current != expected {
                    return Err(Refused(
                        "ticket source changed during verification; repeat checkpoint".into(),
                    ));
                }
                Ok(Value::Null)
            },
            Self::Base(ticket, saved, end, publish) => {
                let base = if ticket.is_empty() { saved } else { ticket };
                Ok(json!([base, publish || base != end]))
            },
            Self::Probe(id, commit, reservation) => {
                let (state, stored): (String, String) = db.query_row(
                    "SELECT state,checkpoint FROM tickets WHERE id=?",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let previous = if state == "checkpointed" {
                    &stored
                } else {
                    &commit
                };
                let arrived = Self::Arrived(id, previous.clone(), reservation).read(db)?;
                Ok(json!([
                    arrived == true && &commit == previous,
                    stored.is_empty() || stored != commit
                ]))
            },
            Self::Publication(id, branch, commit, [run, phase]) => {
                if db.query_row("SELECT EXISTS(SELECT 1 FROM ticket_publications WHERE ticket=? AND branch=? AND (candidate<>? OR session_dir<>? OR phase<>?))",
                    [&id,&branch,&commit,&run,&phase],|r|r.get::<_,bool>(0))? {
                    return Err(Refused(format!("{id}: publication is pending")));
                }
                Ok(Value::Null)
            },
            Self::Arrived(id, commit, reservation) => {
                let (state, checkpoint, held) = db.query_row(
                    "SELECT state,checkpoint,reservation_session_dir,reservation_phase FROM tickets WHERE id=?",
                    [&id], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,[row.get::<_,String>(2)?,row.get::<_,String>(3)?])))?;
                match state.as_str() {
                    "assigned" => Ok(json!(false)),
                    "checkpointed" if reservation[0].is_empty() => Ok(json!(checkpoint == commit)),
                    "checkpointed" if !held[0].is_empty() && held != reservation => {
                        Err(Refused(format!(
                            "{id}: checkpointed holding the reservation of phase {} in {}",
                            held[1], held[0]
                        )))
                    },
                    "checkpointed" => Ok(json!(checkpoint == commit && held == reservation)),
                    _ => Err(Refused(format!(
                        "{id}: cannot become checkpointed from {state}"
                    ))),
                }
            },
            Self::Require(id, gaps) => {
                if !gaps.is_empty() {
                    let names = gaps
                        .into_iter()
                        .map(|(rule, path)| format!("{rule} {path}"))
                        .collect::<Vec<_>>();
                    return Err(Refused(format!(
                        "{id}: unjudged cells: {}",
                        names.join(", ")
                    )));
                }
                Ok(Value::Null)
            },
            Self::Missing(id) => rows(
                db,
                r#"
                WITH ticket AS (SELECT * FROM tickets WHERE id=?1 AND kind!='proposal'),
                owned(rule,path) AS (
                    SELECT c.value->>0,c.value->>1 FROM ticket t,json_each(t.cells) c
                    UNION
                    SELECT r.value,p.value FROM ticket t,
                    json_each(CASE WHEN kind='listed' THEN json_array(t.rule) ELSE t.rules END) r,
                    json_each(CASE WHEN kind='structure' THEN json_array(t.crate) ELSE t.files END) p
                    WHERE json_array_length(t.cells)=0
                )
                SELECT json_array(o.rule,o.path,count(j.id) FILTER(WHERE j.ticket=?1),
                                  count(j.id) FILTER(WHERE j.verdict='removed'),
                                  json_group_array(json_array(j."commit",j.verdict='removed',j.ticket=?1))
                                  FILTER(WHERE j.id IS NOT NULL))
                FROM owned o LEFT JOIN active_judgments j ON j.rule=o.rule AND j.path=o.path
                WHERE NOT EXISTS(SELECT 1 FROM ticket_yields y WHERE y.ticket=?1 AND y.path=o.path)
                GROUP BY o.rule,o.path HAVING count(j.id) FILTER(WHERE j.ticket=?1)=0
                    OR count(j.id) FILTER(WHERE j.verdict='removed')>0
                ORDER BY o.rule,o.path"#,
                &id,
            ),
            // Skip the view when the ticket index has no matching row.
            Self::Latest(id)
                if !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM judgments WHERE ticket=?)",
                    [&id],
                    |row| row.get::<_, bool>(0),
                )? =>
            {
                Ok(json!([]))
            },
            Self::Latest(id) => rows(
                db,
                r#"
                SELECT json_array(j.id,j.rule,j.path,j."commit",j.verdict,j.declared_scope,j.read_files)
                FROM active_judgments j WHERE j.ticket=? AND j.id=(
                    SELECT id FROM active_judgments WHERE ticket=j.ticket AND rule=j.rule AND path=j.path
                    ORDER BY recorded_at DESC,id DESC LIMIT 1) ORDER BY j.id"#,
                &id,
            ),
            Self::Removals(cells) => rows(
                db,
                r#"
                SELECT json_array(id,ticket,rule,path,"commit") FROM active_judgments
                WHERE verdict='removed' AND (rule,path) IN
                    (SELECT value->>0,value->>1 FROM json_each(?))"#,
                &serde_json::to_string(&cells)?,
            ),
            Self::BindingStart(base, ids) => Ok(json!(!base.is_empty() && !ids.is_empty())),
            Self::Bindings(paths) => {
                let paths = serde_json::to_string(&paths)?;
                let judgments = rows(
                    db,
                    r#"
                SELECT json_array(j.path,j.rule,
                    json_object('id',j.id,'ticket',j.ticket,'recorded_at',j.recorded_at,'pin',j.rule_blob,
                                'commit',j."commit",'fingerprint',j.input_fingerprint,'scope',j.input_scope,
                                'declared',j.declared_scope,'reads',json(j.read_files),'verdict',j.verdict),
                    (SELECT json_group_array(d."commit") FROM active_judgments d
                     WHERE d.rule=j.rule AND d.path=j.path AND d.verdict='removed'))
                FROM active_judgments j WHERE j.path IN (SELECT value FROM json_each(?)) AND j.id=(
                    SELECT id FROM active_judgments WHERE rule=j.rule AND path=j.path
                    ORDER BY recorded_at DESC,id DESC LIMIT 1) ORDER BY j.id"#,
                    &paths,
                )?;
                let findings = rows(
                    db,
                    r#"
                SELECT json_array(h.rule,json_object('id',h.finding_id,'path',h.path,'line',h.line,'text',h.text,
                    'pin',h.rule_blob,'followed',h.followed_at,'anchor',h.anchor_commit,
                    'checkpoint',coalesce(t.checkpoint,''),'base',coalesce(t.base,''),'rows',json_array()))
                FROM held_findings h LEFT JOIN tickets t ON t.id=h.ticket
                WHERE h.state IN ('unfiled','filed') AND h.path IN (SELECT value FROM json_each(?))
                ORDER BY h.created_at,h.finding_id"#,
                    &paths,
                )?;
                Ok(json!([judgments, findings]))
            },
        }
    }
}

fn rows(db: &Connection, sql: &str, key: &str) -> Result<Value, WriteError> {
    let mut statement = db.prepare(sql)?;
    let mut values = Vec::new();
    for row in statement.query_map([key], |row| row.get::<_, String>(0))? {
        values.push(serde_json::from_str(&row?)?);
    }
    Ok(Value::Array(values))
}
