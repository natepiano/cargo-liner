//! Choose a finding from the rows visible to the ticket writer.

use std::collections::HashMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::build_marks::Marks;
use super::store::WriteError;
use super::store::WriteError::Refused;
use super::fold::Member;
use std::collections::HashSet;
use std::collections::BTreeSet;

pub(super) fn decide(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        "decide-finding-reopen-check" => {
            let (state, read): (String, bool) = serde_json::from_str(input)?;
            Ok(json!(state == "built" && !read))
        },
        "decide-finding-reopen-hint" => {
            let (proof, tip, proposal): (String, String, String) = serde_json::from_str(input)?;
            if proof == "not_applied" {
                Ok(json!(format!(
                    "built, but not in the code at {tip:.7}: run style_proposals.py reopen --all (issue {proposal})"
                )))
            } else {
                Ok(Value::Null)
            }
        },
        "decide-finding-recheck" => {
            let mut query = db.prepare(
                "SELECT h.finding_id FROM main.held_findings h JOIN main.tickets t ON t.id=h.build_ticket
                 WHERE h.state='filed' AND t.state='merged' AND t.kind='proposal' ORDER BY h.finding_id",
            )?;
            let ids = query
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(ids))
        },
        "decide-finding-marks" => {
            let [marks]: [Marks; 1] = serde_json::from_str(input)?;
            let effects = marks
                .effects(db)
                .map_err(|error| Refused(error.to_string()))?;
            Ok(json!({"effects":effects}))
        },
        "decide-finding-open-build" => {
            let [id, ticket]: [String; 2] = serde_json::from_str(input)?;
            refuse_build(db, &id, &ticket)?;
            Ok(Value::Null)
        },
        "decide-finding-links" => {
            let [id, ticket]: [String; 2] = serde_json::from_str(input)?;
            let mut query = db.prepare("SELECT id,state,checkpoint FROM main.tickets
                WHERE id=? OR EXISTS(SELECT 1 FROM json_each(finding_ids) WHERE value=?) ORDER BY id")?;
            let links = query
                .query_map([ticket, id], |row| {
                    Ok([row.get::<_, String>(0)?, row.get(1)?, row.get(2)?])
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(links))
        },
        "decide-finding-origin" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            let origin = db
                .query_row(
                    "SELECT checkpoint,base FROM main.tickets WHERE id=?",
                    [id],
                    |row| Ok([row.get::<_, String>(0)?, row.get(1)?]),
                )
                .optional()?;
            Ok(json!(origin))
        },
        "decide-finding-build" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            held_rows(db, HeldSelection::Build(id))
        },
        "decide-finding-row" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            held_rows(db, HeldSelection::Identity(id))
        },
        "decide-finding-hold" => hold(db, input),
        "decide-finding-site" => site_keys(input),
        "decide-finding-fold" => fold_candidates(db, input),
        "decide-finding-destination" => fold_destination(input),
        "decide-finding-moves" => fold_moves(db, input),
        "decide-finding-anchor" => anchor(input),
        "decide-finding-later" => later(db, input),
        "decide-finding-current" => {
            let (judgment, ancestor, matched): (Value, bool, bool) = serde_json::from_str(input)?;
            Ok(if ancestor && matched {
                judgment
            } else {
                Value::Null
            })
        },
        "decide-finding-list" => {
            let [selection]: [HeldSelection; 1] = serde_json::from_str(input)?;
            held_rows(db, selection)
        },
        "decide-finding-indices" => {
            let (selection, rows): (HeldSelection, Vec<[String; 2]>) = serde_json::from_str(input)?;
            let indices = rows
                .iter()
                .enumerate()
                .filter_map(|(index, [state, ticket])| match &selection {
                    HeldSelection::All => Some(index),
                    HeldSelection::State(wanted) if wanted == state => Some(index),
                    HeldSelection::Open
                        if state == "unfiled"
                            && matches!(ticket.as_str(), "assigned" | "checkpointed") =>
                    {
                        Some(index)
                    },
                    _ => None,
                })
                .collect::<Vec<_>>();
            Ok(json!(indices))
        },
        "decide-finding-restore-cells" => {
            let (rows, dirs): (Vec<(String, String, String, String)>, Vec<String>) =
                serde_json::from_str(input)?;
            let cells = rows
                .iter()
                .map(|(rule, path, tier, scope)| (rule, cell_owner(path, tier, scope, &dirs)))
                .collect::<BTreeSet<_>>();
            Ok(json!(cells))
        },
        "decide-finding-restore-check" => {
            let (rows, history): (
                Vec<(String, String, String)>,
                HashMap<String, (String, HashMap<String, String>)>,
            ) = serde_json::from_str(input)?;
            for (id, name, pin) in rows {
                let args = std::slice::from_ref(&id);
                waiver(db, "decide-finding-unwaive", args)?;
                let base = name.strip_suffix("#uncovered").unwrap_or(&name);
                let valid = if let Some((current, identities)) = history.get(base) {
                    super::schema::pin_matches(&pin, current, identities)
                } else {
                    false
                };
                if !valid {
                    return Err(Refused(format!("{id}: rule changed since judged")));
                }
                waiver(db, "decide-finding-release", args)?;
            }
            Ok(Value::Null)
        },
        "decide-finding-actor" => {
            let (kind, by, decline, ids): (String, String, bool, Vec<String>) =
                serde_json::from_str(input)?;
            let blank = by
                .trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
                .is_empty();
            match kind.as_str() {
                "person" if blank => {
                    return Err(Refused("held waive --person requires a name".into()));
                },
                "unit" if !decline && blank => {
                    return Err(Refused("held waive --ticket requires a ticket".into()));
                },
                "person" | "ledger" => (),
                "unit" if !decline => (),
                _ => return Err(Refused("decline requires a person or the ledger".into())),
            }
            let mut seen = std::collections::HashSet::new();
            let ids = ids
                .into_iter()
                .filter(|id| seen.insert(id.clone()))
                .collect::<Vec<_>>();
            Ok(json!([
                kind,
                if kind == "ledger" { "ledger" } else { &by },
                ids
            ]))
        },
        "decide-finding-decline-cells" => decline_cells(db, input),
        "decide-finding-newest" => newest(db, input),
        "decide-finding-decline" => decline(db, input),
        "decide-finding-replace" | "decide-finding-waive" => {
            waiver(db, action, &serde_json::from_str::<Vec<String>>(input)?)
        },
        "decide-finding-inputs" => holding_inputs(db, input),
        "decide-finding-cell" => cell(db, input),
        "decide-finding-live" => {
            let (rule, path, dirs, tier, scope): (String, String, Vec<String>, String, String) =
                serde_json::from_str(input)?;
            let request = serde_json::to_string(&(&rule, &path, &dirs, true, &tier, &scope))?;
            if cell(db, &request)? == json!([]) {
                let request = serde_json::to_string(&(&rule, &path, &dirs, false, &tier, &scope))?;
                let rows: Vec<[String; 2]> = serde_json::from_value(cell(db, &request)?)?;
                let inactive = rows
                    .iter()
                    .map(|[id, state]| format!("\n{id}: {state}"))
                    .collect::<String>();
                return Err(Refused(format!(
                    "{rule}: {path}: cannot record held without a live held finding.{inactive}\nA waived finding is the user's decision and does not make a cell held; hold a new finding with held add first, or record waived when only waived findings remain."
                )));
            }
            Ok(Value::Null)
        },
        "decide-finding-paths" | "decide-finding-builds" | "decide-finding-proposal" => {
            proposals(db, action, input)
        },
        "decide-finding-file"
        | "decide-finding-retained"
        | "decide-finding-move"
        | "decide-finding-duplicate" => filing(db, action, input),
        "decide-finding-unfold" => {
            super::unfold::plan(db).map_err(|error| Refused(error.to_string()))
        },
        _ => Err(Refused("unknown finding decision".into())),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AnchorRead {
    Judgment,
    Candidates,
    Proof,
}

#[derive(Deserialize)]
struct AnchorEvidence {
    read:       AnchorRead,
    #[serde(default)]
    follow:     Option<String>,
    #[serde(default)]
    recorded:   String,
    judging:    Vec<[String; 2]>,
    #[serde(default)]
    resolved:   HashMap<String, String>,
    #[serde(default)]
    blobs:      HashMap<String, String>,
    #[serde(default)]
    lines:      HashMap<String, String>,
    #[serde(default)]
    expected:   String,
    #[serde(default)]
    continuity: Option<bool>,
}

fn trimmed(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
}

fn anchor(input: &str) -> Result<Value, WriteError> {
    let [proof]: [AnchorEvidence; 1] = serde_json::from_str(input)?;
    let (revisions, missing): (&[String], &str) = if let Some(commit) = &proof.follow {
        (
            std::slice::from_ref(commit),
            "last follow commit is missing",
        )
    } else if !proof.recorded.is_empty() {
        (
            std::slice::from_ref(&proof.recorded),
            "recorded anchor commit is missing",
        )
    } else if let Some(pair) = proof.judging.first() {
        (pair, "")
    } else {
        (&[], "no judging ticket for source anchor")
    };
    let mut candidates = Vec::new();
    for revision in revisions.iter().filter(|value| !value.is_empty()) {
        let Some(commit) = proof.resolved.get(revision) else {
            return Ok(json!({"resolve":revision}));
        };
        if !commit.is_empty() && !candidates.contains(&commit) {
            if matches!(proof.read, AnchorRead::Judgment) {
                return Ok(json!({"commit":commit}));
            }
            candidates.push(commit);
        }
    }
    match proof.read {
        AnchorRead::Judgment => return Ok(json!({"commit":""})),
        AnchorRead::Candidates => return Ok(json!({"candidates":candidates})),
        AnchorRead::Proof => {},
    }
    if !missing.is_empty() {
        return Ok(match candidates.first() {
            Some(commit) => json!({"commit":commit}),
            None => json!({"reason":missing}),
        });
    }
    if let [checkpoint, base] = candidates.as_slice() {
        let Some(blob) = proof.blobs.get(*base) else {
            return Ok(json!({"blobs":[base,checkpoint]}));
        };
        if !blob.is_empty() && proof.blobs.get(*checkpoint) == Some(blob) {
            return Ok(json!({"commit":base}));
        }
    }
    let expected = trimmed(&proof.expected);
    let mut matches = Vec::new();
    for commit in &candidates {
        let Some(line) = proof.lines.get(*commit) else {
            return Ok(json!({"lines":candidates}));
        };
        if !expected.is_empty() && trimmed(line) == expected {
            matches.push(*commit);
        }
    }
    Ok(match matches.as_slice() {
        [] => json!({"reason":"no source anchor matches the stored coordinate"}),
        [commit] => json!({"commit":commit}),
        [checkpoint, base, ..] => match proof.continuity {
            None => json!({"continuity":[base,checkpoint]}),
            Some(true) => json!({"commit":base}),
            Some(false) => {
                json!({"reason":"source anchor is ambiguous between base and checkpoint"})
            },
        },
    })
}

#[derive(Deserialize)]
struct LaterJudgment {
    id:         String,
    rule:       String,
    path:       String,
    ticket:     String,
    pin:        String,
    current:    String,
    tier:       String,
    scope:      String,
    crates:     Vec<String>,
    identities: HashMap<String, String>,
}

fn later(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let [request]: [LaterJudgment; 1] = serde_json::from_str(input)?;
    let cell = if request.tier == "D" && request.scope == "manifest" {
        owner(&request.path, Some(&request.crates))
    } else {
        &request.path
    };
    let pin = if request.pin.is_empty() {
        &request.current
    } else {
        &request.pin
    };
    let (cutoff, followed) = db.query_row(
        "SELECT CASE WHEN followed_at='' THEN created_at ELSE updated_at END,followed_at!=''
        FROM held_findings WHERE finding_id=?",
        [&request.id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
    )?;
    let mut query=db.prepare(r#"SELECT json_array(id,verdict,ticket,input_fingerprint,"commit",input_scope,declared_scope,read_files,rule_blob),
        verdict!='removed' AND recorded_at>?3 FROM active_judgments
        WHERE rule=?1 AND path=?2 AND (ticket=?4 OR (verdict!='removed' AND recorded_at>?3))
        ORDER BY recorded_at DESC,id DESC"#)?;
    let mut rows = query.query(params![request.rule, cell, cutoff, request.ticket])?;
    let mut missing = std::collections::BTreeSet::new();
    let mut latest = Value::Null;
    let mut holder = Vec::new();
    while let Some(row) = rows.next()? {
        let data: Value = serde_json::from_str(&row.get::<_, String>(0)?)?;
        let blob = data[8].as_str().unwrap_or_default();
        let (Some(old), Some(target)) = (request.identities.get(blob), request.identities.get(pin))
        else {
            missing.insert(blob.to_owned());
            missing.insert(pin.clone());
            continue;
        };
        if old.is_empty() || old != target {
            continue;
        }
        if data[2] == request.ticket {
            holder.push(data[3].clone());
        }
        if latest.is_null() && row.get::<_, bool>(1)? {
            latest = data;
        }
    }
    if !missing.is_empty() {
        return Ok(json!({"pins":missing}));
    }
    if latest.is_null()
        || latest[2] == request.ticket
        || holder.contains(&latest[3])
        || (holder.is_empty() && !followed)
    {
        return Ok(Value::Null);
    }
    Ok(json!({"row":latest,"cell":cell}))
}

fn fold_candidates(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (id, filing, families): (
        Option<String>,
        bool,
        Option<HashMap<String, Option<String>>>,
    ) = serde_json::from_str(input)?;
    if let Some(key) = &id {
        let eligible = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM held_findings WHERE finding_id=? AND build_ticket=''
             AND substr(path,-9)='_tests.rs' AND (? OR state IN ('unfiled','filed')))",
            params![key, filing],
            |row| row.get::<_, bool>(0),
        )?;
        if !eligible {
            return Ok(json!([]));
        }
    }
    let rows = super::fold::members(db, id.as_deref())?;
    let Some(families) = families else {
        return Ok(json!(rows));
    };
    let mut indices = HashMap::new();
    let mut groups: Vec<Vec<Member>> = Vec::new();
    for row in rows {
        let rule = row.rule.strip_suffix("#uncovered").unwrap_or(&row.rule);
        if families.get(rule).and_then(|family| family.as_deref()) != Some("modules") {
            continue;
        }
        let index = *indices
            .entry((row.rule.clone(), row.path.clone()))
            .or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
        groups[index].push(row);
    }
    Ok(json!(groups))
}

fn lead(rows: &[Member]) -> Option<&Member> {
    rows.iter().find(|row| row.filed).or_else(|| rows.first())
}

// An execution checkout can supply a different catalog from the repository.
fn fold_destination(input: &str) -> Result<Value, WriteError> {
    let (mut rows, evidence): (Vec<Member>, Value) = serde_json::from_str(input)?;
    let Some(first) = lead(&rows) else {
        return Ok(Value::Null);
    };
    if evidence.is_null() {
        return Ok(
            json!({"tree":if first.anchor.is_empty(){"HEAD"}else{&first.anchor},"path":first.path}),
        );
    }
    let Some(owner) = evidence["path"].as_str() else {
        return Ok(Value::Null);
    };
    let module = evidence["module"].as_str().unwrap_or_default();
    let files = super::unfold::file_names().map_err(|error| Refused(error.to_string()))?;
    rows.retain(|row| super::unfold::moves(&files, &row.description, &row.path, owner));
    let Some(first) = lead(&rows) else {
        return Ok(Value::Null);
    };
    let anchor = if first.anchor.is_empty() {
        let Some(head) = evidence["head"].as_str() else {
            return Ok(json!({"head":true}));
        };
        head
    } else {
        &first.anchor
    };
    let path = &first.path;
    let text = format!("Move the whole file {path} into the inline {module} module in {owner}.");
    Ok(
        json!({"key":[first.rule,path,"test-file-move",owner,module,first.pin,anchor],
        "first":first.id,"anchor":anchor,"text":text,"before":format!("The whole test file {path} is a separate sibling module."),
        "after":format!("{text} Replace its external module declaration. Keep all items, imports, attributes and comments. Remove the sibling file."),
        "members":rows.iter().map(|row|&row.id).collect::<Vec<_>>() }),
    )
}

fn fold_moves(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let [plans]: [Vec<Value>; 1] = serde_json::from_str(input)?;
    let mut moves = Vec::new();
    let pattern =
        regex::Regex::new(r"^Move the whole file \S+ into the inline \S+ module in (\S+)\.$")
            .map_err(|error| Refused(error.to_string()))?;
    for plan in plans {
        let identity = plan["identity"].as_str().unwrap_or_default();
        if !super::fold::available(db, identity)? || plan["members"] == json!([identity]) {
            continue;
        }
        let first = plan["first"].as_str().unwrap_or_default();
        let (rule, path) = db.query_row(
            "SELECT rule,path FROM held_findings WHERE finding_id=?",
            [first],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        let captures = pattern
            .captures(plan["text"].as_str().unwrap_or_default())
            .ok_or_else(|| Refused(format!("{identity}: invalid whole file move")))?;
        moves.push(json!([rule, path, &captures[1], plan]));
    }
    Ok(json!(moves))
}

fn split_span(text: &str) -> Vec<&str> {
    text.split_terminator([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
    .collect()
}

#[derive(Deserialize)]
struct HoldSite {
    rule:   String,
    path:   String,
    line:   i64,
    text:   String,
    blob:   String,
    change: [String; 3],
}

impl HoldSite {
    fn keys(&self, replaced: &str) -> Value {
        let mut fields = vec![
            json!(self.rule),
            json!(self.path),
            json!(self.line),
            json!(self.text),
            json!(self.blob),
        ];
        let site = fields.clone();
        fields.extend(self.change.iter().map(|part| json!(part)));
        if replaced.is_empty() {
            return json!([site, fields]);
        }
        fields.push(json!(replaced));
        let first = fields.clone();
        fields.push(json!("replacement"));
        json!([first, fields])
    }
}

fn site_keys(input: &str) -> Result<Value, WriteError> {
    let (site, reach): (HoldSite, String) = serde_json::from_str(input)?;
    let HoldSite {
        rule,
        path,
        line,
        change,
        ..
    } = &site;
    if !super::paths::under(path, &reach) {
        return Err(Refused(format!("{rule}: {path} is outside rule reach")));
    }
    let [kind, before, after] = change;
    if !matches!(kind.as_str(), "rename" | "type" | "restructure") || *line < 1 {
        return Err(Refused(
            "held finding requires a valid kind and positive line".into(),
        ));
    }
    let before = before.replace("\r\n", "\n");
    let after = after.replace("\r\n", "\n");
    let span = split_span(&before);
    let proposed = split_span(&after);
    if !span.is_empty()
        && proposed.len() > span.len()
        && proposed.windows(span.len()).any(|window| window == span)
    {
        return Err(Refused(format!(
            "{rule}: after text must replace the whole before span, not keep it with added lines"
        )));
    }
    Ok(site.keys(""))
}

fn hold(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (ids, site, ticket): ([String; 2], HoldSite, String) = serde_json::from_str(input)?;
    let anchor = db
        .query_row("SELECT base FROM tickets WHERE id=?", [ticket], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .unwrap_or_default();
    let HoldSite {
        rule,
        path,
        line,
        text,
        blob,
        change,
    } = &site;
    let [kind, before, after] = change;
    let mut free = Vec::new();
    let mut query = db.prepare(
        "SELECT kind=? AND before=? AND after=?,state='withdrawn' AND EXISTS(
 SELECT 1 FROM rule_body_withdrawals w WHERE w.finding_id=h.finding_id)
 FROM held_findings h WHERE finding_id=?",
    )?;
    for id in &ids {
        match query
            .query_row([kind, before, after, id], |r| {
                Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?))
            })
            .optional()?
        {
            Some((true, true)) => return Ok(json!({"keys":site.keys(id)})),
            Some((true, false)) => {
                return Ok(json!({"identity":id,"anchor":anchor,"change":"take_over"}));
            },
            Some((false, _)) => {},
            None => free.push(id),
        }
    }
    let followed=db.query_row("SELECT finding_id FROM held_findings WHERE rule=? AND path=? AND text=? AND kind=? AND before=? AND after=? AND rule_blob=? AND followed_at!='' AND state IN ('unfiled','filed') ORDER BY abs(line-?),finding_id LIMIT 1",params![rule,path,text,kind,before,after,blob,line],|r|r.get::<_,String>(0)).optional()?;
    if let Some(id) = followed {
        return Ok(json!({"identity":id,"anchor":anchor,"change":"take_over"}));
    }
    let first = free.first().ok_or_else(|| {
        Refused(format!(
            "{rule}: other changes hold both finding ids of {path}:{line}"
        ))
    })?;
    Ok(
        json!({"identity":first,"anchor":anchor,"change":{"new":{"rule":rule,"rule_blob":blob,"kind":kind,"before":before,"after":after}}}),
    )
}

fn cell_owner<'a>(path: &'a str, tier: &str, scope: &str, dirs: &'a [String]) -> &'a str {
    if tier == "D" && scope == "manifest" {
        super::schema::owner(dirs, path)
    } else {
        path
    }
}

fn cell(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (rule, path, crates, open, tier, scope): (
        String,
        String,
        Vec<String>,
        bool,
        String,
        String,
    ) = serde_json::from_str(input)?;
    let mut q=db.prepare("SELECT finding_id,path,state FROM held_findings WHERE rule=? AND (NOT ? OR state IN ('unfiled','filed')) ORDER BY created_at,finding_id")?;
    let mut rows = q.query(params![rule, open])?;
    let mut selected = Vec::new();
    while let Some(row) = rows.next()? {
        let site: String = row.get(1)?;
        if cell_owner(&site, &tier, &scope, &crates) == path {
            selected.push([row.get::<_, String>(0)?, row.get::<_, String>(2)?]);
        }
    }
    Ok(json!(selected))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum HeldSelection {
    All,
    State(String),
    Open,
    Structure(Value),
    Identity(String),
    Build(String),
    Proposal(String),
    Reservation(Vec<String>),
}

// Keep the projection in HeldFindingRow order.
pub(super) fn held_rows(db: &Connection, selection: HeldSelection) -> Result<Value, WriteError> {
    let (filter, key) = match selection {
        HeldSelection::All => ("ORDER BY h.created_at,h.finding_id",String::new()),
        HeldSelection::State(state) => ("WHERE h.state=? ORDER BY h.created_at,h.finding_id",state),
        HeldSelection::Open => ("WHERE h.state='unfiled' AND t.state IN ('assigned','checkpointed') ORDER BY h.created_at,h.finding_id",String::new()),
        HeldSelection::Structure(ticket) => (
            "WHERE json_array_length(?1,'$.cells')>0 AND (
            (h.state NOT IN ('waived','built','withdrawn') AND h.rule IN (SELECT value FROM json_each(?1,'$.rules'))
            AND h.path IN (SELECT value FROM json_each(?1,'$.files')))
            OR (h.state='waived' AND h.rule IN (SELECT json_extract(value,'$[0]') FROM json_each(?1,'$.cells'))))
            ORDER BY h.created_at,h.finding_id",serde_json::to_string(&ticket)?),
        HeldSelection::Build(id) => (
            "WHERE h.build_ticket=? AND h.state='filed' ORDER BY h.finding_id",
            id,
        ),
        HeldSelection::Identity(id) => ("WHERE h.finding_id=?", id),
        HeldSelection::Proposal(path) => (
            "WHERE h.proposal=? ORDER BY h.created_at,h.finding_id",
            path,
        ),
        HeldSelection::Reservation(ids) => (
            "JOIN json_each(?) j ON h.finding_id=j.value ORDER BY j.key",
            serde_json::to_string(&ids)?,
        ),
    };
    let mut query = db.prepare(&format!("SELECT json_array(h.finding_id,h.rule,h.path,h.line,h.text,h.kind,h.before,h.after,h.rule_blob,h.ticket,h.state,h.proposal,
 h.build_ticket,h.withdrawn_by,h.person_read_by,h.duplicate_of,h.unwaived_by,h.followed_from,h.followed_from_line,h.followed_at,h.declaration_gone_at,h.waive_provenance,h.waived_by,
 coalesce(w.rule_blob,''),coalesce(r.name,''),coalesce(r.line,0),coalesce(r.text,''),coalesce(r.kind,''),coalesce(r.reason,''),coalesce(t.state,''),
 CASE WHEN h.state!='withdrawn' THEN w.finding_id IS NOT NULL
      WHEN w.finding_id IS NOT NULL THEN 'body'
      WHEN u.unfolded_at!='' THEN 'unfolded'
      WHEN h.duplicate_of!='' THEN 'duplicate'
      WHEN h.declaration_gone_at!='' THEN 'gone'
      WHEN h.proposal!='' THEN 'exception'
      ELSE 'judged' END,coalesce(u.unfolded_at,''))
 FROM held_findings h LEFT JOIN rule_body_withdrawals w ON w.finding_id=h.finding_id LEFT JOIN fold_withdrawals u ON u.finding_id=h.finding_id
 LEFT JOIN rename_dispositions r ON r.finding_id=h.finding_id LEFT JOIN tickets t ON t.id=h.ticket {filter}"))?;
    let mut rows = if query.parameter_count() == 0 {
        query.query([])?
    } else {
        query.query([key])?
    };
    let mut findings = Vec::new();
    while let Some(row) = rows.next()? {
        findings.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
    }
    Ok(Value::Array(findings))
}

fn proposals(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    if action == "decide-finding-proposal" {
        let [path]: [String; 1] = serde_json::from_str(input)?;
        return held_rows(db, HeldSelection::Proposal(path));
    }
    let sql = if action == "decide-finding-paths" {
        "SELECT DISTINCT proposal FROM held_findings WHERE proposal<>'' ORDER BY proposal"
    } else {
        "SELECT h.finding_id FROM held_findings h JOIN tickets t ON t.id=h.build_ticket WHERE h.state='filed' AND t.state NOT IN ('merged','dropped')"
    };
    let mut q = db.prepare(sql)?;
    Ok(json!(
        q.query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    ))
}

fn filing(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    let args: Vec<String> = serde_json::from_str(input)?;
    let Some(id) = args.first() else {
        return Err(Refused("missing finding".into()));
    };
    let (state,proposal,from,duplicate,build)=db.query_row("SELECT state,proposal,moved_from,
 CASE WHEN NOT EXISTS(SELECT 1 FROM rule_body_withdrawals WHERE finding_id=h.finding_id)
 AND NOT EXISTS(SELECT 1 FROM fold_withdrawals WHERE finding_id=h.finding_id AND unfolded_at!='') THEN duplicate_of ELSE '' END,build_ticket
 FROM held_findings h WHERE finding_id=?",[id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).optional()?.ok_or_else(||Refused(format!("unknown held finding {id}")))?;
    match (action, args.as_slice()) {
        ("decide-finding-retained", [_]) => {
            if state == "withdrawn" && !duplicate.is_empty() {
                let text = db
                    .query_row(
                        "SELECT text FROM held_findings WHERE finding_id=?",
                        [&duplicate],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .ok_or_else(|| Refused(format!("unknown held finding {duplicate}")))?;
                if text.starts_with("Move the whole file ") {
                    return Ok(Value::String(duplicate));
                }
            }
            Ok(Value::String(id.clone()))
        },
        ("decide-finding-file", [_, target]) => match state.as_str() {
            "filed" if &proposal == target => Ok(Value::Bool(false)),
            "unfiled" => Ok(Value::Bool(true)),
            _ => Err(Refused(format!(
                "{id}: cannot file finding in state {state}"
            ))),
        },
        ("decide-finding-move", [_, source, target]) => {
            if &from == source {
                if &proposal != target {
                    return Err(Refused(format!(
                        "{id}: moved from {source} to {proposal}, not {target}"
                    )));
                }
                return Ok(Value::Bool(false));
            }
            if state != "filed" || &proposal != source {
                return Err(Refused(format!("{id}: finding is not filed to {source}")));
            }
            if live_build(db, &build)? {
                return Err(Refused(format!("{id}: live build ticket {build}")));
            }
            Ok(Value::Bool(true))
        },
        ("decide-finding-duplicate", [_, target, qualified]) => {
            if state == "withdrawn"
                && &proposal == target
                && !duplicate.is_empty()
                && &duplicate == qualified
            {
                return Ok(Value::Null);
            }
            if !matches!(state.as_str(), "filed" | "built") {
                return Err(Refused(format!(
                    "{id}: cannot withdraw a {state} finding as a duplicate"
                )));
            }
            refuse_build(db, id, &build)?;
            Ok(Value::String(proposal))
        },
        _ => Err(Refused("invalid filing request".into())),
    }
}

fn live_build(db: &Connection, ticket: &str) -> Result<bool, WriteError> {
    if ticket.is_empty() {
        return Ok(false);
    }
    db.query_row(
        "SELECT state NOT IN ('merged','dropped') FROM tickets WHERE id=?",
        [ticket],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Refused(format!("unknown ticket {ticket}")))
}
fn refuse_build(db: &Connection, id: &str, ticket: &str) -> Result<(), WriteError> {
    if live_build(db, ticket)? {
        return Err(Refused(format!(
            "{id}: build ticket {ticket} still holds the finding"
        )));
    }
    Ok(())
}

const NEWEST: &str = r#"SELECT json_array(id,rule,path,"commit",ticket,worker,rule_blob,input_scope,input_fingerprint,declared_scope,read_files,
 (SELECT id FROM active_judgments WHERE rule=?1 AND path=?2 ORDER BY recorded_at DESC,id DESC LIMIT 1))
 FROM active_judgments WHERE rule=?1 AND path=?2 AND verdict='held' ORDER BY recorded_at DESC,id DESC LIMIT 1"#;

fn newest(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let cell: [String; 2] = serde_json::from_str(input)?;
    let row = db
        .query_row(NEWEST, cell, |r| r.get::<_, String>(0))
        .optional()?;
    Ok(serde_json::from_str(row.as_deref().unwrap_or("null"))?)
}

fn decline_cells(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (groups, ids, unknown, revision, commit, findings): (
        Vec<(String, String, Vec<String>, String)>,
        Vec<String>,
        Vec<String>,
        i64,
        String,
        Value,
    ) = serde_json::from_str(input)?;
    let unchanged: bool = db.query_row(
        "SELECT revision=? AND (SELECT tip FROM sync WHERE id=1)=? FROM ledger_revision WHERE id=1",
        params![revision, commit],
        |r| r.get(0),
    )?;
    if !unchanged || held_rows(db, HeldSelection::Reservation(ids.clone()))? != findings {
        return Ok(
            json!({"retry":"the findings or their judgments changed while they were declined; rerun"}),
        );
    }
    let mut seen = unknown
        .into_iter()
        .collect::<HashSet<_>>();
    let mut query = db.prepare(NEWEST)?;
    let mut answers = Vec::new();
    let mut updates = Vec::new();
    for (rule, path, members, answer) in groups {
        seen.extend(members);
        let row = query
            .query_row([rule, path], |r| r.get::<_, String>(0))
            .optional()?;
        let value: Value = serde_json::from_str(row.as_deref().unwrap_or("null"))?;
        if value.is_null() != (answer == "missing") {
            return Ok(json!({"retry":"the held judgment changed during decline"}));
        }
        if answer == "waived" {
            updates.push(value[0].clone())
        }
        answers.push(value);
    }
    if seen != ids.into_iter().collect() {
        return Ok(json!({"retry":"the findings changed during decline"}));
    }
    Ok(json!({"rows":answers,"updates":updates}))
}

fn decline(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (ids, found): (Vec<String>, HashSet<String>) =
        serde_json::from_str(input)?;
    if let Some(missing) = ids.iter().find(|id| !found.contains(*id)) {
        return Err(Refused(format!("unknown held finding {missing}")));
    }
    let mut query = db.prepare(
        "WITH chosen AS (SELECT value AS id,key AS position FROM json_each(?1))
         SELECT finding_id,rule,path,rule_blob,state,position FROM held_findings
         JOIN chosen ON finding_id=chosen.id ORDER BY position",
    )?;
    let encoded = serde_json::to_string(&ids)?;
    let mut rows = query.query([&encoded])?;
    let mut newest = db.prepare(NEWEST)?;
    let mut findings = Vec::new();
    let mut judgments = Vec::new();
    let mut cells = HashMap::<_, usize>::new();
    while let Some(row) = rows.next()? {
        let rule: String = row.get(1)?;
        let path: String = row.get(2)?;
        let id: String = row.get(0)?;
        let state: String = row.get(4)?;
        if matches!(state.as_str(), "built" | "withdrawn") {
            return Err(Refused(format!("{id}: finding already {state}")));
        }
        let pin: String = row.get(3)?;
        let key = (rule.clone(), path.clone());
        if let Some(index) = cells.get(&key) {
            judgments.push(Value::clone(&judgments[*index]));
        } else {
            let data = newest
                .query_row([&rule, &path], |r| r.get::<_, String>(0))
                .optional()?;
            let _ = cells.insert(key, judgments.len());
            judgments.push(serde_json::from_str::<Value>(
                data.as_deref().unwrap_or("null"),
            )?);
        }
        findings.push([id, rule, path, pin]);
    }
    let mut other = db.prepare(
        "WITH chosen AS (SELECT value AS id FROM json_each(?1))
         SELECT DISTINCT rule,path FROM held_findings
         WHERE state NOT IN ('waived','built','withdrawn')
         AND finding_id NOT IN (SELECT id FROM chosen)
         AND rule IN (SELECT rule FROM held_findings JOIN chosen ON finding_id=chosen.id)",
    )?;
    let remaining = other
        .query_map([&encoded], |r| Ok([r.get::<_, String>(0)?, r.get(1)?]))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"findings": findings, "judgments": judgments, "remaining": remaining}))
}

fn waiver(db: &Connection, action: &str, args: &[String]) -> Result<Value, WriteError> {
    let Some(id) = args.first() else {
        return Err(Refused("missing finding".into()));
    };
    let (state,ticket,build,provenance)=db.query_row("SELECT state,ticket,build_ticket,waive_provenance FROM held_findings WHERE finding_id=?",[id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).optional()?.ok_or_else(||Refused(format!("unknown held finding {id}")))?;
    match (action, args) {
        ("decide-finding-waive", [_, actor, by]) => {
            if actor == "unit" && by != &ticket {
                return Err(Refused(format!(
                    "{id}: ticket {by} did not judge this finding; expected {ticket}"
                )));
            }
            Ok(Value::Bool(
                state != "withdrawn" && !(state == "waived" && actor == "unit"),
            ))
        },
        ("decide-finding-replace", [_, person @ ..]) => {
            if state != "waived" {
                return Err(Refused(format!("{id}: cannot replace a {state} finding")));
            }
            match provenance.as_str() {
                "ledger" => return Err(Refused(format!("{id}: cannot replace a ledger waive"))),
                "person" => {
                    return Err(Refused(format!(
                        "{id}: cannot replace a person's waived finding; use the person-attributed unwaive path"
                    )));
                },
                "unrecorded" if person.is_empty() => {
                    return Err(Refused(format!(
                        "{id}: unrecorded waive requires held replace --person <name>"
                    )));
                },
                _ => {},
            }
            let mut detail = format!("replaced waived finding {id}");
            if let [by] = person {
                if by
                    .trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
                    .is_empty()
                {
                    return Err(Refused(format!(
                        "{id}: held replace --person requires a name"
                    )));
                }
                detail.push_str("; unwaived by ");
                detail.push_str(by);
            }
            Ok(Value::String(detail))
        },
        ("decide-finding-unwaive", [_]) => {
            if state != "waived" {
                return Err(Refused(format!("{id}: cannot unwaive a {state} finding")));
            }
            Ok(Value::Null)
        },
        ("decide-finding-release", [_]) => {
            refuse_build(db, id, &build)?;
            let judging = db
                .query_row(
                    "SELECT state FROM tickets WHERE id=? AND state IN ('assigned','checkpointed')",
                    [&ticket],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            if let Some(status) = judging {
                return Err(Refused(format!(
                    "{id}: {status} ticket {ticket} still holds the finding"
                )));
            }
            Ok(Value::Null)
        },
        _ => Err(Refused("invalid waiver request".into())),
    }
}

#[derive(Deserialize)]
struct HoldingCell {
    rule:    String,
    path:    String,
    crates:  Vec<String>,
    pin:     String,
    current: String,
    valid:   bool,
    scope:   String,
    tier:    String,
    blob:    Option<String>,
}

// Read all candidate judgments in order of specificity on the caller connection.
fn holding_inputs(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let HoldingCell {
        rule,
        path,
        crates,
        pin,
        current,
        valid,
        scope,
        tier,
        blob,
    } = serde_json::from_str(input)?;
    let mut findings=db.prepare("SELECT h.finding_id,h.path,h.line,h.text,h.rule_blob,h.ticket,h.followed_at,h.followed_from,h.anchor_commit,
        coalesce(t.checkpoint,''),coalesce(t.base,'') FROM held_findings h LEFT JOIN tickets t ON t.id=h.ticket
        WHERE h.rule=? AND h.state IN ('unfiled','filed') ORDER BY h.created_at,h.finding_id")?;
    let mut rows = findings.query([&rule])?;
    let mut judgments = None;
    let mut selected = Vec::new();
    while let Some(row) = rows.next()? {
        let text = |i: usize| row.get::<_, String>(i);
        let site = text(1)?;
        if path != cell_owner(&site, &tier, &scope, &crates) {
            continue;
        }
        let followed = text(6)?;
        let judged = if followed.is_empty() {
            site.clone()
        } else {
            text(7)?
        };
        let query = match &mut judgments {
            Some(statement) => statement,
            None => judgments.insert(db.prepare(r#"SELECT path,id,ticket,recorded_at,rule_blob,"commit",input_fingerprint,input_scope,declared_scope,read_files,verdict
        FROM active_judgments WHERE rule=? AND ticket=? ORDER BY length(path) DESC,recorded_at DESC,id DESC"#)?),
        };
        let mut entries = query.query([&rule, &text(5)?])?;
        let mut evidence = Vec::new();
        while let Some(entry) = entries.next()? {
            let field = |i: usize| entry.get::<_, String>(i);
            if super::paths::under(&judged, &field(0)?) {
                evidence.push(json!({"id":entry.get::<_,i64>(1)?,"ticket":field(2)?,"recorded_at":field(3)?,"pin":field(4)?,
                    "commit":field(5)?,"fingerprint":field(6)?,"scope":field(7)?,"declared":field(8)?,
                    "reads":serde_json::from_str::<Value>(&field(9)?)?,"verdict":field(10)?}));
            }
        }
        selected.push(json!({"id":text(0)?,"path":site,"line":row.get::<_,i64>(2)?,"text":text(3)?,
          "pin":text(4)?,"followed":followed,"anchor":text(8)?,"checkpoint":text(9)?,"base":text(10)?,"rows":evidence}));
    }
    if selected.is_empty() {
        return Ok(json!({"conflicts":[]}));
    }
    if pin == current
        && valid
        && scope == "file"
        && tier != "D"
        && let Some(blob) = blob
    {
        let mut conflicts = Vec::new();
        for finding in &selected {
            let row = &finding["rows"][0];
            if finding["pin"] != pin
                || row["pin"] != pin
                || row["scope"] != "file"
                || !row["reads"].is_null()
            {
                return Ok(Value::Array(selected));
            }
            if row["fingerprint"] == blob {
                conflicts.push(finding["id"].clone());
            }
        }
        return Ok(json!({"conflicts":conflicts}));
    }
    Ok(Value::Array(selected))
}

fn owner<'a>(site: &'a str, crates: Option<&'a [String]>) -> &'a str {
    crates.map_or(site, |dirs| super::schema::owner(dirs, site))
}
