//! Read footprint inputs and publish proofs on the caller's ledger connection.

use std::collections::BTreeSet;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::cells;
use super::cells::Publication;
use super::paths::FootprintPaths;
use super::store::WriteError;

#[derive(Deserialize)]
struct FindingSources {
    finding:       String,
    ticket:        String,
    rule_blob:     String,
    build_tickets: Vec<String>,
    rule:          String,
    built:         bool,
}

fn edges(request: &str) -> Result<Value, WriteError> {
    let (sources, searches): (Vec<FindingSources>, BTreeSet<[String; 2]>) =
        serde_json::from_str(request)?;
    let mut rows = Vec::new();
    for source in sources {
        rows.push(("held_findings", source.finding, ""));
        rows.push(("tickets", source.ticket, ""));
        rows.push(("rule_texts", source.rule_blob, ""));
        for ticket in source.build_tickets {
            rows.push(("tickets", ticket, ""));
        }
        if !source.built {
            let base = source
                .rule
                .strip_suffix("#uncovered")
                .unwrap_or(&source.rule)
                .to_owned();
            rows.push(("judgment_rule", source.rule, ""));
            rows.push(("judgment_rule", base, ""));
            rows.push(("built_membership", "built".to_owned(), ""));
        }
    }
    let mut seen = HashSet::new();
    rows.retain(|row| seen.insert(row.clone()));
    let mut result = json!(rows);
    if let Value::Array(items) = &mut result {
        for [group, commit] in searches {
            items.push(json!(["search_domain", group, commit]));
        }
    }
    Ok(result)
}

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-search-maintain" => {
            let (enabled, locked, depth): (bool, bool, usize) = serde_json::from_str(request)?;
            Ok(json!(enabled && !locked && depth == 0))
        },
        "decide-search-identity" => {
            let ([finding, path, kind, before, after, inputs], locale): ([String; 6], [String; 3]) =
                serde_json::from_str(request)?;
            let mut query = db.prepare(
                "SELECT path FROM finding_needs WHERE finding_id=?1
                UNION SELECT path FROM blocked_finding_needs WHERE finding_id=?1 ORDER BY path",
            )?;
            let paths = query.query_map([finding], |row| row.get::<_, String>(0))?;
            let needs = paths.collect::<Result<Vec<_>, _>>()?;
            Ok(json!([path, kind, before, after, needs, inputs, locale]))
        },
        "lookup-footprint-dependencies" => {
            let [objects]: [Vec<(String, bool)>; 1] = serde_json::from_str(request)?;
            if objects.iter().any(|(_, available)| !available) {
                return Ok(Value::Null);
            }
            Ok(json!(objects.into_iter().map(|(id, _)| id).collect::<BTreeSet<_>>()))
        },
        "lookup-footprint-valid" => {
            let (available, approvals): (bool, Vec<[bool; 2]>) = serde_json::from_str(request)?;
            Ok(json!(available && approvals.iter().all(|[old, new]| old == new)))
        },
        "lookup-footprint-edges" => edges(request),
        "lookup-footprint-paths" => {
            let (finding, computed): (String, Vec<String>) = serde_json::from_str(request)?;
            let mut files = FootprintPaths::default();
            for path in computed {
                files.add(&path);
            }
            let mut query = db.prepare(
                "SELECT path FROM finding_needs WHERE finding_id=?1
                UNION SELECT path FROM blocked_finding_needs WHERE finding_id=?1 ORDER BY path",
            )?;
            for path in query.query_map([finding], |row| row.get::<_, String>(0))? {
                files.add(&path?);
            }
            Ok(json!(files.paths))
        },
        "lookup-footprint-objects" => {
            let [catalog]: [String; 1] = serde_json::from_str(request)?;
            let mut query = db.prepare(
                "SELECT DISTINCT objects.value FROM refill_findings f,json_each(f.objects) objects
                WHERE f.catalog=? AND f.view LIKE 'footprint:%'",
            )?;
            let objects = query.query_map([catalog], |row| row.get::<_, String>(0))?;
            Ok(json!(objects.collect::<Result<Vec<_>, _>>()?))
        },
        "lookup-footprint" | "lookup-footprint-follow-outcome" => {
            let key: [String; 2] = serde_json::from_str(request)?;
            // The stored proofs use the original Python type names.
            let projection = if action == "lookup-footprint-follow-outcome" {
                "CASE json_extract(r.result,'$.tuple[0].type')
                 WHEN 'scripts.style.style_ledger.DeclarationInPlace' THEN 'in_place'
                 WHEN 'scripts.style.style_ledger.DeclarationNotRead' THEN 'not_read'
                 ELSE json_extract(r.result,'$.tuple[0]') END"
            } else {
                "r.result"
            };
            let proof = db
                .query_row(
                    &format!("SELECT {projection},f.objects,f.approvals FROM refill_findings f
                JOIN refill_finding_results r ON r.digest=f.result
                WHERE f.consumer_key=? AND f.input_identity=? AND f.dirty_version=0"),
                    key,
                    |row| Ok([row.get::<_, String>(0)?, row.get(1)?, row.get(2)?]),
                )
                .optional()?;
            Ok(json!(proof))
        },
        _ => Err(WriteError::Refused("unknown footprint lookup".into())),
    }
}

pub(super) fn save(db: &Connection, request: &str) -> Result<(), WriteError> {
    let (mut publication, encoded): (Publication, String) = serde_json::from_str(request)?;
    if cells::versions(db)? != publication.versions {
        return Ok(());
    }
    let field = |name: &str| {
        publication
            .values
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| WriteError::Refused(format!("missing footprint {name}")))
    };
    let key = field("consumer_key")?;
    let digest = field("result")?;
    let finding = field("finding_id")?;
    publication.edges.insert(
        0,
        ["finding_needs_membership".into(), finding, String::new()],
    );
    let previous = db
        .query_row(
            "SELECT result FROM refill_findings WHERE consumer_key=?",
            [key],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    db.execute(
        "INSERT OR IGNORE INTO refill_finding_results VALUES (?,?)",
        [&digest, &encoded],
    )?;
    cells::replace(db, "refill_findings", publication)?;
    if let Some(old) = previous.filter(|old| *old != digest) {
        db.execute(
            "DELETE FROM refill_finding_results WHERE digest=?1
            AND NOT EXISTS (SELECT 1 FROM refill_findings WHERE result=?1)",
            [old],
        )?;
    }
    Ok(())
}
