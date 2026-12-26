//! Compare the verified ticket with the ledger while the caller holds the write lock.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::reservation;
use super::write_error::WriteError;
use super::write_error::WriteError::Refused;

const SNAPSHOT: &str = r#"
SELECT json_object(
    'id',id,'unit',unit,'kind',kind,'family',family,'rule',rule,'crate',crate,
    'files',json(files),'sites',json(sites),'rules',json(rules),'rule_blobs',json(rule_blobs),
    'state',state,'branch',branch,'checkpoint',checkpoint,'created_at',created_at,
    'updated_at',updated_at,'base',base,'proposal',proposal,'cells',json(cells),
    'finding_ids',json(finding_ids),
    'widened',(SELECT json_group_array(json_object('path',path,'reason',reason,
        'widened_by',widened_by,'widened_at',widened_at)) FROM
        (SELECT * FROM ticket_widened_paths WHERE ticket=?1 ORDER BY path)),
    'yielded',(SELECT json_group_array(json_object('path',path,'yielded_at',recorded_at))
        FROM (SELECT * FROM ticket_yields WHERE ticket=?1 ORDER BY path)),
    'removed',(SELECT json_group_array(json_object('rule',rule,'path',path,'commit',"commit",
        'state','removed by ticket ' || ?1 || ' at ' || substr("commit",1,7)))
        FROM (SELECT j.rule,j.path,j."commit" FROM active_judgments j
              WHERE j.ticket=?1 AND j.verdict='removed' AND j.id=(
                  SELECT id FROM active_judgments WHERE ticket=j.ticket AND rule=j.rule AND path=j.path
                  ORDER BY recorded_at DESC,id DESC LIMIT 1) ORDER BY j.rule,j.path,j."commit"))
) FROM tickets WHERE id=?1"#;

pub(super) fn read(db: &Connection, request: &str) -> Result<Value, WriteError> {
    let (id, branch, plan, checked): (String, String, String, Value) =
        serde_json::from_str(request)?;
    let encoded = db
        .query_row(SNAPSHOT, [&id], |row| row.get::<_, String>(0))
        .optional()?
        .ok_or_else(|| Refused(format!("unknown ticket {id}")))?;
    let current: Value = serde_json::from_str(&encoded)?;
    reservation::read(
        db,
        "decide-reservation-publication",
        &json!([id]).to_string(),
    )?;
    reservation::read(
        db,
        "decide-reservation-blocked",
        &json!([id, current["finding_ids"]]).to_string(),
    )?;
    if current != checked {
        return Ok(Value::Bool(false));
    }
    reservation::read(
        db,
        "decide-reservation-prepare",
        &json!([id, branch, plan]).to_string(),
    )
}
