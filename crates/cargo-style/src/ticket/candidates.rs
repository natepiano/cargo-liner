//! Read candidate owners, matching ideas and the listed sites at one tip.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;
use std::path::PathBuf;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::LedgerRevision;
use crate::rename_admission;
use crate::sites::Catalog;
use crate::sites::SiteProjection;
use crate::source_lines;
use crate::tokenizer;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Candidates {
    RecordCandidate {
        ticket: String,
        path:   String,
        line:   i64,
        idea:   String,
    },
    #[serde(rename = "drop_candidates")]
    Drop { idea: String },
    ListedSites {
        tip:   String,
        rules: BTreeSet<String>,
    },
    RefreshCandidateSites {
        checkout: PathBuf,
        current:  Observation,
        previous: Option<Observation>,
    },
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    commit:     String,
    catalog:    String,
    pins:       BTreeSet<(String, String)>,
    regex_tool: String,
}

impl Candidates {
    pub(super) fn read(self, db: &Connection, repo: &Path) -> Result<Value, Box<dyn Error>> {
        let revision = LedgerRevision::read(db)?;
        let mut reply = match self {
            Self::RecordCandidate {
                ticket,
                path,
                line,
                idea,
            } => record(db, &ticket, &path, line, &idea)?,
            Self::Drop { idea } => {
                let count: i64 = db.query_row(
                    "SELECT count(*) FROM rule_candidates WHERE idea=?",
                    [&idea],
                    |row| row.get(0),
                )?;
                if count == 0 {
                    return Err(format!(
                        "no rule candidate has the idea {}",
                        rename_admission::python_repr(&idea)
                    )
                    .into());
                }
                json!({"count":count,"idea":idea})
            },
            Self::ListedSites { tip, rules } => listed(db, repo, &tip, &rules)?,
            Self::RefreshCandidateSites {
                checkout,
                current,
                previous,
            } => current.refresh(db, repo, &checkout, previous.as_ref())?,
        };
        // Older listing ledgers have no revision table.
        if let LedgerRevision::Revision(number) = revision {
            reply["revision"] = json!(number);
        }
        Ok(reply)
    }
}

fn record(
    db: &Connection,
    ticket: &str,
    path: &str,
    line: i64,
    idea: &str,
) -> Result<Value, Box<dyn Error>> {
    if path.starts_with('/') || path.split('/').any(|part| part == "..") {
        return Err(format!("path must be relative to the repository: {path}").into());
    }
    if line < 1
        || idea.chars().all(tokenizer::python_space)
        || source_lines::split_lines(idea).count() != 1
    {
        return Err("candidate requires a positive line and one line of text".into());
    }
    let unit: String = db
        .query_row("SELECT unit FROM tickets WHERE id=?", [ticket], |row| {
            row.get(0)
        })
        .optional()?
        .ok_or_else(|| format!("unknown ticket {ticket}"))?;
    let normalized = path
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .collect::<Vec<_>>()
        .join("/");
    let path = if normalized.is_empty() {
        "."
    } else {
        &normalized
    };
    Ok(json!({"candidate":{"ticket":ticket,"unit":unit,"path":path,"line":line,"idea":idea}}))
}

fn listed(
    db: &Connection,
    repo: &Path,
    commit: &str,
    rules: &BTreeSet<String>,
) -> Result<Value, Box<dyn Error>> {
    let mut source = FindingSource::open(repo)?;
    let tip = source.tip(commit)?;
    let mut query = db.prepare(
        "SELECT rule,path,line,text FROM listed_sites
        WHERE tip=? AND rule IN (SELECT value FROM json_each(?)) ORDER BY rule,path,line,text",
    )?;
    let mut rows = query.query([commit, &serde_json::to_string(rules)?])?;
    let mut sites = Vec::new();
    while let Some(row) = rows.next()? {
        let rule: String = row.get(0)?;
        let path: String = row.get(1)?;
        let line: i64 = row.get(2)?;
        let text: String = row.get(3)?;
        sites.push(json!([rule, path, tip.crate_of(&path), line, text]));
    }
    Ok(json!({"sites":sites}))
}

impl Observation {
    fn refresh(
        &self,
        db: &Connection,
        repo: &Path,
        checkout: &Path,
        previous: Option<&Self>,
    ) -> Result<Value, Box<dyn Error>> {
        let mut query = db.prepare("SELECT rule,rule_blob FROM listed_rules WHERE tip=?")?;
        let markers = query
            .query_map([&self.commit], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<BTreeSet<_>, _>>()?;
        if markers.is_empty() && self.pins.is_empty() {
            return Ok(json!({"status":"empty","observation":previous}));
        }
        if markers == self.pins {
            if previous == Some(self) {
                return Ok(json!({"status":"matching","observation":self}));
            }
            if previous.is_none()
                && !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM refill_candidates WHERE catalog=?)",
                    [&self.catalog],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(json!({"status":"legacy","observation":self}));
            }
        }
        let catalog = Catalog::read(checkout)?;
        let mut source = FindingSource::open(repo)?;
        let CommitResolution::Resolved(commit) = source.resolve_commit(&self.commit)? else {
            return Err(format!("commit {} is unavailable", self.commit).into());
        };
        if commit != &self.commit {
            return Err(format!(
                "cargo style sites listed tip {commit}, but the refill reads {}",
                self.commit
            )
            .into());
        }
        let pins = catalog.listing_pins().collect::<BTreeSet<_>>();
        if !pins.iter().copied().eq(self
            .pins
            .iter()
            .map(|(rule, blob)| (rule.as_str(), blob.as_str())))
        {
            return Err(format!(
                "cargo style sites listed rules {}, but the refill reads {}",
                pin_list(pins),
                pin_list(
                    self.pins
                        .iter()
                        .map(|(rule, blob)| (rule.as_str(), blob.as_str()))
                )
            )
            .into());
        }
        let tip = source.tip(&self.commit)?;
        let membership = catalog.membership(
            repo,
            db,
            &self.commit,
            &mut source,
            &tip,
            SiteProjection::Coordinates,
        )?;
        let mut sites = Vec::new();
        for (rule, blob) in &self.pins {
            for site in membership.coordinates(rule) {
                sites.push((rule, blob, &site.path, site.line, &site.text));
            }
        }
        Ok(
            json!({"status":"replace","observation":self,"listing":{"tip":self.commit,"pins":self.pins,"sites":sites}}),
        )
    }
}

fn pin_list<'a>(pins: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let pairs = pins
        .into_iter()
        .map(|(rule, blob)| {
            format!(
                "({}, {})",
                rename_admission::python_repr(rule),
                rename_admission::python_repr(blob)
            )
        })
        .collect::<Vec<_>>();
    format!("[{}]", pairs.join(", "))
}
