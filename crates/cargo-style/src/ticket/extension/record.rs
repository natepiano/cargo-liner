//! Select the ticket cell and its latest correction under the caller's lock.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::paths;
use super::store::WriteError;
use super::store::WriteError::Refused;

pub(super) fn decide(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        "decide-record-candidate" => {
            let (ticket, path, line, idea): (String, String, i64, String) =
                serde_json::from_str(input)?;
            return super::candidate::record(db, &ticket, &path, line, &idea);
        },
        "decide-record-latest-held" => {
            let mut query=db.prepare(r#"SELECT j.rule,j.path,j."commit" FROM active_judgments j WHERE j.verdict='held'
                AND j.id=(SELECT latest.id FROM active_judgments latest WHERE latest.rule=j.rule AND latest.path=j.path
                ORDER BY latest.recorded_at DESC,latest.id DESC LIMIT 1)"#)?;
            let rows = query
                .query_map([], |r| Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?]))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            return Ok(json!(rows));
        },
        "decide-record-source" => {
            let (rule, repo, stack): (String, String, Vec<String>) = serde_json::from_str(input)?;
            if rule.starts_with("global:") {
                return Ok(Value::Null);
            }
            return super::schema::decide(
                db,
                "decide-rule-checkout",
                &serde_json::to_string(&(repo, stack))?,
            );
        },
        "decide-record-begin" => {
            let (verdict, file, reads): (String, bool, bool) = serde_json::from_str(input)?;
            if file && !scoped(&verdict) {
                return Err(Refused(format!(
                    "{verdict}: file input scope requires clean, exception or held"
                )));
            }
            if verdict == "removed" && reads {
                return Err(Refused(
                    "removed: --reads requires clean, exception or held".into(),
                ));
            }
            return Ok(json!(verdict == "removed"));
        },
        "decide-record-deletion-scope" => {
            let (tier, scope, path, dirs): (String, String, String, Vec<String>) =
                serde_json::from_str(input)?;
            return Ok(json!(cell_scope(
                &tier,
                &scope,
                &path,
                super::schema::owner(&dirs, &path)
            )));
        },
        "decide-record-proposal" => {
            let (id, kind, files, yielded): (
                String,
                String,
                Vec<String>,
                std::collections::HashSet<String>,
            ) = serde_json::from_str(input)?;
            if kind != "proposal" {
                return Err(Refused(format!(
                    "{id}: cells are for proposal tickets only"
                )));
            }
            return Ok(json!(
                files
                    .into_iter()
                    .filter(|file| !yielded.contains(file))
                    .collect::<Vec<_>>()
            ));
        },
        "decide-record-components" => {
            let (names, catalog, metadata): (Vec<String>, Value, Vec<(String, String, bool)>) =
                serde_json::from_str(input)?;
            let mut refresh = false;
            let mut components = Vec::new();
            for name in names {
                let selected = match component(db, &name, &catalog) {
                    Ok(selected) => selected,
                    Err(Refused(_)) => continue,
                    Err(error) => return Err(error),
                };
                let (index, tier): (usize, String) = serde_json::from_value(selected)?;
                let (scope, reach, has) = metadata
                    .get(index)
                    .ok_or_else(|| Refused(format!("{name}: missing rule metadata")))?;
                let listed = super::candidates::listed(&tier, *has);
                refresh |= listed;
                components.push(json!([name, tier, scope, reach, listed]));
            }
            return Ok(json!([refresh, components]));
        },
        "decide-record-proposal-cells" => {
            let (components, mut request): (
                Vec<(String, String, String, String, bool)>,
                RecordInputs,
            ) = serde_json::from_str(input)?;
            let mut accepted = Vec::new();
            for (name, tier, scope, reach, listed) in components {
                request.rule = name;
                request.tier = tier;
                request.scope = scope;
                request.reach = reach;
                request.listed = listed;
                let paths: Vec<String> = serde_json::from_value(request.select(db)?)?;
                accepted.extend(paths.into_iter().map(|path| (request.rule.clone(), path)));
            }
            accepted.sort();
            return Ok(json!(accepted));
        },
        "decide-record-conflicts" => {
            let (rule, path, ids): (String, String, Vec<String>) = serde_json::from_str(input)?;
            if !ids.is_empty() {
                return Err(Refused(format!(
                    "{rule}: {path}: cannot record clean with open held rows: {}",
                    ids.join(", ")
                )));
            }
            return Ok(Value::Null);
        },
        "decide-record-correctable" => {
            let (ticket, rule, path, ids): (String, String, String, Vec<String>) =
                serde_json::from_str(input)?;
            if ids.is_empty() {
                return Err(Refused(format!(
                    "{ticket}: {rule} {path}: cannot correct clean to held without open held rows"
                )));
            }
            return Ok(Value::Null);
        },
        "decide-record-listing" => return super::candidates::plan(input),
        "decide-record-listed" => {
            let (tier, has): (String, bool) = serde_json::from_str(input)?;
            return Ok(json!(super::candidates::listed(&tier, has)));
        },
        "decide-record-draft" => {
            let (draft, showrunner): (super::create::TicketDraft, bool) =
                serde_json::from_str(input)?;
            return Ok(json!(draft.check_fields(
                &serde_json::from_str::<Vec<String>>(&draft.files)?,
                &serde_json::from_str::<Vec<String>>(&draft.rules)?,
                showrunner
            )?));
        },
        "decide-record-site-paths" => {
            let (paths, mut patterns, dirs, reach): (
                Vec<(String, String, bool)>,
                Vec<String>,
                Vec<String>,
                String,
            ) = serde_json::from_str(input)?;
            let mut owners = Vec::with_capacity(paths.len());
            let mut ignored = None;
            for (raw, path, exists) in paths {
                super::create::check_path(&raw)?;
                if !exists {
                    owners.push(None);
                    continue;
                }
                let filters = match &ignored {
                    Some(filters) => filters,
                    None => {
                        ignored.insert(super::schema::Ignore::new(std::mem::take(&mut patterns))?)
                    },
                };
                let include = !filters.matches(&path) && paths::under(&path, &reach);
                owners.push(include.then(|| super::schema::owner(&dirs, &path).to_owned()));
            }
            return Ok(json!(owners));
        },
        "decide-record-paths" => {
            let [paths]: [Vec<String>; 1] = serde_json::from_str(input)?;
            for path in &paths {
                super::create::check_path(path)?;
            }
            return Ok(Value::Null);
        },
        "decide-record-rules" => {
            let (names, catalog): (Vec<String>, Value) = serde_json::from_str(input)?;
            let mut selected = Vec::new();
            for name in names {
                selected.push(component(db, &name, &catalog)?);
            }
            return Ok(Value::Array(selected));
        },
        "decide-record-pins" => {
            let [pins]: [Vec<(String, String, String)>; 1] = serde_json::from_str(input)?;
            return Ok(json!(
                pins.into_iter()
                    .find(|(_, expected, actual)| expected != actual)
                    .map(|(id, _, _)| format!("{id}: rule changed while pinning; rerun"))
            ));
        },
        _ => {},
    }
    if action == "decide-record-inputs" {
        let [request]: [RecordInputs; 1] = serde_json::from_str(input)?;
        return request.select(db);
    }
    if action == "decide-record-lock" {
        let (ticket, path, revision): (String, String, i64) = serde_json::from_str(input)?;
        let (saved, released): (i64, bool) = db.query_row(
            "SELECT revision, EXISTS(SELECT 1 FROM ticket_yields WHERE ticket=? AND path=?)
             FROM ledger_revision WHERE id=1",
            [&ticket, &path],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if saved != revision {
            return Ok(Value::Bool(false));
        }
        if released {
            return Err(Refused(format!("{ticket}: {path} was yielded")));
        }
        return Ok(Value::Bool(true));
    }
    if action == "decide-record-generation" {
        let [rule]: [String; 1] = serde_json::from_str(input)?;
        return Ok(json!(db.query_row(
            "SELECT generation FROM rule_generations WHERE rule=?",
            [rule],
            |row| row.get::<_, i64>(0)
        )?));
    }
    let [ticket, rule, path]: [String; 3] = serde_json::from_str(input)?;
    match action {
        "decide-record-correction" => correction(db, &ticket, &rule, &path),
        "decide-record-cell" => cell_revision(db, &ticket, &rule, &path),
        "decide-record-removed" => {
            let row = db
                .query_row(
                    "SELECT cells,base,kind,crate,files,rule,rules FROM tickets WHERE id=?",
                    [&ticket],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                        ))
                    },
                )
                .optional()?;
            let Some((cells, base, kind, member, files, listed, rules)) = row else {
                return Err(Refused(format!("unknown ticket {ticket}")));
            };
            let explicit: Vec<[String; 2]> = serde_json::from_str(&cells)?;
            let owned = if explicit.is_empty() {
                (if kind == "structure" {
                    member == path
                } else {
                    serde_json::from_str::<Vec<String>>(&files)?.contains(&path)
                }) && (if kind == "listed" {
                    listed == rule
                } else {
                    serde_json::from_str::<Vec<String>>(&rules)?.contains(&rule)
                })
            } else {
                explicit.iter().any(|[r, p]| r == &rule && p == &path)
            };
            if !owned || yielded(db, &ticket, &path)? {
                return Err(Refused(format!(
                    "{ticket}: {rule} {path} is outside ticket cells"
                )));
            }
            if base.is_empty() {
                return Err(Refused(format!(
                    "{ticket}: no start commit, so its own commits are not known"
                )));
            }
            Ok(Value::String(base))
        },
        _ => Err(Refused("unknown record decision".into())),
    }
}

fn component(db: &Connection, name: &str, catalog: &Value) -> Result<Value, WriteError> {
    let request = serde_json::to_string(&(name, true, catalog))?;
    super::schema::decide(db, "decide-rule-select", &request)
}

fn yielded(db: &Connection, ticket: &str, path: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ticket_yields WHERE ticket=? AND path=?)",
        [ticket, path],
        |row| row.get(0),
    )
}

fn correction(db: &Connection, ticket: &str, rule: &str, path: &str) -> Result<Value, WriteError> {
    let state = db
        .query_row("SELECT state FROM tickets WHERE id=?", [ticket], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .ok_or_else(|| Refused(format!("unknown ticket {ticket}")))?;
    if state != "merged" {
        return Err(Refused(format!(
            "{ticket}: clean-to-held correction requires a merged ticket"
        )));
    }
    let (id,verdict,event)=db.query_row("SELECT j.id,j.verdict,c.finding_ids FROM judgments j LEFT JOIN held_cell_corrections c ON c.judgment_id=j.id WHERE j.ticket=? AND j.rule=? AND j.path=? ORDER BY j.recorded_at DESC,j.id DESC LIMIT 1",[ticket,rule,path],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).optional()?.ok_or_else(||Refused(format!("{ticket}: no recorded cell for {rule} {path}")))?;
    match (verdict.as_str(), event) {
        ("held", Some(ids)) => Ok(json!([id, ids])),
        ("clean", _) => Ok(json!([id, null])),
        _ => Err(Refused(format!(
            "{ticket}: {rule} {path}: correction requires clean, found {verdict}"
        ))),
    }
}

#[derive(Deserialize)]
struct RecordInputs {
    rule:     String,
    tier:     String,
    reach:    String,
    scope:    String,
    commit:   String,
    crates:   Vec<String>,
    rust:     Vec<String>,
    files:    Vec<String>,
    paths:    Vec<String>,
    listed:   bool,
    verdict:  String,
    declared: String,
    reads:    Option<Vec<String>>,
}

fn verdict_check(verdict: &str) -> &str {
    match verdict {
        "clean" => "conflicts",
        "held" => "live",
        _ => "none",
    }
}

fn scoped(verdict: &str) -> bool { matches!(verdict, "clean" | "exception" | "held") }

fn cell_scope<'a>(tier: &str, scope: &'a str, path: &str, member: &str) -> &'a str {
    match tier {
        "D" if path.ends_with(".rs") && path != member && scope != "manifest" => "module",
        "D" if scope == "file" && path == member => "crate",
        _ => scope,
    }
}

impl RecordInputs {
    fn member<'a>(&'a self, path: &str) -> &'a str { super::schema::owner(&self.crates, path) }

    fn select(&self, db: &Connection) -> Result<Value, WriteError> {
        let mut sites = Vec::new();
        if self.listed {
            let mut query=db.prepare("SELECT DISTINCT path FROM listed_sites WHERE rule=? AND tip=(SELECT tip FROM sync WHERE id=1)")?;
            sites = query
                .query_map([&self.rule], |row| row.get::<_, String>(0))?
                .collect::<Result<_, _>>()?;
        }
        let mut accepted = Vec::new();
        for path in &self.paths {
            if let Err(reason) = self.check(path, &sites) {
                if self.verdict.is_empty() {
                    continue;
                }
                return Err(reason);
            }
            if !self.verdict.is_empty() {
                return self.inputs(path);
            }
            accepted.push(path);
        }
        Ok(json!(accepted))
    }

    fn check(&self, path: &str, sites: &[String]) -> Result<(), WriteError> {
        let rule = &self.rule;
        if !paths::under(path, &self.reach) {
            return Err(Refused(format!("{rule}: {path} is outside rule reach")));
        }
        match self.tier.as_str() {
            "A" | "E" => {
                return Err(Refused(format!(
                    "{rule}: tier {} has no judgment cells in this phase",
                    self.tier
                )));
            },
            "B" => {
                if !sites.iter().any(|site| site == path) {
                    return Err(Refused(format!(
                        "{rule}: {path} holds no listed site at the synced tip"
                    )));
                }
                if !self.files.iter().any(|file| file == path) {
                    return Err(Refused(format!(
                        "{rule}: {path} is not a file at {}",
                        self.commit
                    )));
                }
            },
            "D" => {
                if !self
                    .rust
                    .iter()
                    .chain(sites)
                    .any(|file| file == path || self.member(file) == path)
                {
                    return Err(Refused(format!(
                        "{rule}: {path} must name a crate, included Rust file or listed site"
                    )));
                }
            },
            _ => {
                if !self.rust.iter().any(|file| file == path) {
                    return Err(Refused(format!(
                        "{rule}: {path} is not an included Rust file"
                    )));
                }
            },
        }
        Ok(())
    }

    fn inputs(&self, path: &str) -> Result<Value, WriteError> {
        let rule = &self.rule;
        let verdict = &self.verdict;
        let mut scope = if self.tier == "B" && !path.ends_with(".rs") {
            "file"
        } else {
            cell_scope(&self.tier, &self.scope, path, self.member(path))
        };
        let allowed =
            matches!(scope, "crate" | "module") && self.rust.iter().any(|file| file == path);
        let scoped = scoped(verdict);
        if let Some(reads) = &self.reads {
            if self.declared != "rule" {
                return Err(Refused("--reads requires --input-scope rule".into()));
            }
            if !scoped {
                return Err(Refused(format!(
                    "{verdict}: --reads requires clean, exception or held"
                )));
            }
            if !allowed {
                return Err(Refused(format!(
                    "{rule}: {path}: --reads requires a crate or module cell of an included Rust file"
                )));
            }
            for name in reads {
                super::create::check_path(name)?;
            }
            if reads.is_empty() {
                return Err(Refused("--reads requires at least one file".into()));
            }
            let names = reads
                .iter()
                .map(|name| {
                    let normalized = name
                        .split('/')
                        .filter(|part| !matches!(*part, "" | "."))
                        .collect::<Vec<_>>()
                        .join("/");
                    if normalized.is_empty() {
                        ".".to_owned()
                    } else {
                        normalized
                    }
                })
                .collect::<std::collections::BTreeSet<_>>();
            if let Some(name) = names.iter().find(|name| !self.files.contains(name)) {
                return Err(Refused(format!("{name}: no file at {}", self.commit)));
            }
            return Ok(json!([scope, "rule", names, verdict_check(verdict)]));
        }
        if self.declared.is_empty() && allowed && scoped {
            return Err(Refused(format!(
                "{rule}: {path}: say --input-scope file (the verdict rests on this file alone; it stays current when other files change) or --input-scope rule (the verdict rests on the rule's crate or module scope)"
            )));
        }
        let mut declared = "rule";
        if self.declared == "file" && scope != "file" {
            if !allowed {
                return Err(Refused(format!(
                    "{rule}: {path}: file input scope requires an included Rust file, not a manifest or crate cell"
                )));
            }
            scope = "file";
            declared = "file";
        }
        Ok(json!([scope, declared, null, verdict_check(verdict)]))
    }
}

fn cell_revision(
    db: &Connection,
    ticket: &str,
    rule: &str,
    path: &str,
) -> Result<Value, WriteError> {
    let (revision, cells) = db.query_row(
                "SELECT r.revision,t.cells FROM ledger_revision r LEFT JOIN tickets t ON t.id=? AND t.id<>'' WHERE r.id=1",
                [ticket],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
            ).optional()?.ok_or_else(|| Refused("ledger_revision: missing row 1".into()))?;
    if let Some(encoded) = cells {
        let explicit: Vec<[String; 2]> = serde_json::from_str(&encoded)?;
        if !explicit.is_empty() && !explicit.iter().any(|[r, p]| r == rule && p == path) {
            return Err(Refused(format!(
                "{ticket}: {rule} {path} is outside ticket cells"
            )));
        }
    }
    Ok(Value::from(revision))
}
