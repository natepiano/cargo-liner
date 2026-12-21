//! Plan an assignment or a change to the paths of an open ticket.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::error::Error;
use std::path::Path;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::PathAttributes;
use super::ReservationBase;
use super::ReservationRole;
use super::ReservedMove;
use super::ReservedPath;
use super::TicketReservation;
use super::paths;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::SearchFiles;
use crate::finding_source::TreeBlobs;
use crate::footprint::NameSearch;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::FindingKind;
use crate::ledger_read::LedgerRevision;
use crate::rename_classifiers;
use crate::rename_classifiers::FileRenamePlan;
use crate::rename_classifiers::FindingChange;
use crate::rename_classifiers::RenameClassifiers;
use crate::rename_classifiers::RenameIntent;
use crate::request::NameWordClass;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Change {
    Assign,
    Plan,
    Update {
        previous: TicketReservation,
        release:  bool,
    },
}

#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("{0}")]
    Invalid(String),
    #[error("overlap: {} held by ticket {holder}", paths.join(", "))]
    Overlap { paths: Vec<String>, holder: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReservationRequest {
    id:         String,
    change:     Change,
    #[serde(default)]
    report:     bool,
    trees:      Option<(String, BTreeSet<String>)>,
    checkpoint: Option<String>,
    #[serde(default)]
    freed:      HashSet<String>,
    #[serde(default)]
    yielded:    Vec<String>,
    #[serde(default)]
    branch_tip: String,
    #[serde(default)]
    head:       String,
    #[serde(default)]
    actual:     Vec<String>,
    #[serde(default)]
    word_class: NameWordClass,
}

impl ReservationRequest {
    pub(crate) fn read(self, db: &Connection, repo: &Path) -> Result<Value, Box<dyn Error>> {
        let report = self.report;
        let revision = LedgerRevision::read(db)?;
        match self.plan(db, repo) {
            Ok(plan) => Ok(json!({"plan":plan,"revision":revision})),
            Err(error) if report => match error.downcast_ref::<Refusal>() {
                Some(Refusal::Invalid(reason)) => Ok(json!({"refused":reason,"revision":revision})),
                Some(Refusal::Overlap { paths, holder }) => {
                    Ok(json!({"overlap":paths,"holder":holder,"revision":revision}))
                },
                None => Err(error),
            },
            Err(error) => Err(error),
        }
    }

    pub(crate) fn after_yield(
        db: &Connection,
        repo: &Path,
        id: String,
        path: String,
        freed: HashSet<String>,
        word_class: NameWordClass,
    ) -> Result<Value, Box<dyn Error>> {
        let saved: String = db
            .query_row(
                "SELECT plan FROM ticket_reservations WHERE ticket=?",
                [&id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| format!("{id}: missing saved reservation"))?;
        let previous = serde_json::from_str(&saved)?;
        Self {
            id,
            change: Change::Update {
                previous,
                release: true,
            },
            report: true,
            trees: None,
            checkpoint: None,
            freed,
            yielded: vec![path],
            branch_tip: String::new(),
            head: String::new(),
            actual: Vec::new(),
            word_class,
        }
        .read(db, repo)
    }

    pub(crate) fn widen_overlap(
        db: &Connection,
        repo: &Path,
        id: &str,
        paths: Vec<String>,
    ) -> Result<Value, Box<dyn Error>> {
        let revision = LedgerRevision::read(db)?;
        let mut query = db.prepare("SELECT t.id,t.state,t.base,t.branch,r.plan FROM tickets t
            LEFT JOIN ticket_reservations r ON r.ticket=t.id
            WHERE t.id<>? AND t.state IN ('assigned','checkpointed','queued') ORDER BY t.created_at,t.id")?;
        let mut rows = query.query([id])?;
        let mut source = FindingSource::open(repo)?;
        let wanted = paths.into_iter().collect();
        while let Some(row) = rows.next()? {
            let holder: String = row.get(0)?;
            let plan: TicketReservation = if row.get::<_, String>(1)? == "queued" {
                let mut base: String = row.get(2)?;
                let branch: String = row.get(3)?;
                if base.is_empty()
                    && !branch.is_empty()
                    && let CommitResolution::Resolved(commit) = source.resolve_commit(&branch)?
                {
                    base.clone_from(commit);
                }
                if base.is_empty() {
                    let CommitResolution::Resolved(commit) = source.resolve_commit("HEAD")? else {
                        return Err("cannot resolve HEAD for queued reservations".into());
                    };
                    base.clone_from(commit);
                }
                let request = Self {
                    id:         holder.clone(),
                    change:     Change::Plan,
                    report:     false,
                    trees:      None,
                    checkpoint: None,
                    freed:      HashSet::new(),
                    yielded:    Vec::new(),
                    branch_tip: base,
                    head:       String::new(),
                    actual:     Vec::new(),
                    word_class: NameWordClass::Ascii,
                };
                let mut plan = request.plan(db, repo)?;
                plan.paths
                    .retain(|path| path.1 != ReservationRole::RecordedNeed);
                plan
            } else {
                let encoded: String = row
                    .get::<_, Option<String>>(4)?
                    .ok_or_else(|| format!("{holder}: missing saved reservation"))?;
                serde_json::from_str(&encoded)?
            };
            let common = plan.into_open_reservations().overlaps(&wanted, &[]);
            if !common.is_empty() {
                return Ok(json!({"revision":revision,"overlap":[holder,common]}));
            }
        }
        Ok(json!({"revision":revision,"overlap":null}))
    }

    fn plan(self, db: &Connection, repo: &Path) -> Result<TicketReservation, Box<dyn Error>> {
        let id = &self.id;
        let mut query = db.prepare(
            "SELECT unit,kind,base,checkpoint,files,crate,finding_ids,state='queued',
            coalesce((SELECT tip FROM sync WHERE id=1),'') FROM tickets WHERE id=?",
        )?;
        let mut rows = query.query([id])?;
        let row = rows.next()?.ok_or_else(|| format!("unknown ticket {id}"))?;
        let unit: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let mut base: String = row.get(2)?;
        if let Some((requested, _)) = &self.trees {
            base.clone_from(requested);
        } else if base.is_empty() {
            base = match &self.change {
                Change::Update { previous, .. } => match &previous.base {
                    ReservationBase::Recorded(commit) => commit.clone(),
                    ReservationBase::Unrecorded => String::new(),
                },
                _ if self.branch_tip.is_empty() => self.head,
                _ => self.branch_tip,
            };
        }
        let mut plan = TicketReservation {
            base:       base.clone().into(),
            paths:      self
                .actual
                .into_iter()
                .map(|path| ReservedPath(path, ReservationRole::CheckpointEdit))
                .collect(),
            names:      Vec::new(),
            moves:      Vec::new(),
            attributes: PathAttributes::Skip,
            roots:      Vec::new(),
        };
        let mut widened = db.prepare("SELECT path FROM ticket_widened_paths WHERE ticket=?")?;
        for path in widened.query_map([id], |r| r.get(0))? {
            plan.paths
                .push(ReservedPath(path?, ReservationRole::WidenedPath));
        }
        if kind == "proposal" {
            let mut source = FindingSource::open(repo)?;
            let mut ids: String = row.get(6)?;
            if !self.freed.is_empty() {
                let mut kept: Vec<String> = serde_json::from_str(&ids)?;
                kept.retain(|finding| !self.freed.contains(finding));
                ids = serde_json::to_string(&kept)?;
            }
            plan.proposal(db, &mut source, id, &ids, row.get(7)?, &base)?;
            let commits = match self.trees {
                Some((_, commits)) => commits,
                None => BTreeSet::from([base, self.checkpoint.unwrap_or(row.get(3)?), row.get(8)?]),
            };
            plan.references(&mut source, &commits, self.word_class)?;
        } else {
            let files: Vec<String> = serde_json::from_str(&row.get::<_, String>(4)?)?;
            if files.is_empty() {
                if kind == "structure" {
                    plan.roots.push(row.get(5)?);
                } else if plan.paths.is_empty() {
                    return Err(Refusal::Invalid(format!("{id}: empty pipeline footprint")).into());
                }
            }
            let mut statement = db.prepare("SELECT path FROM ticket_yields WHERE ticket=?")?;
            let mut yielded = statement
                .query_map([id], |r| r.get(0))?
                .collect::<Result<HashSet<String>, _>>()?;
            yielded.extend(self.yielded);
            plan.paths.extend(
                files
                    .into_iter()
                    .filter(|p| !yielded.contains(p))
                    .map(|p| ReservedPath(p, ReservationRole::Source)),
            );
        }
        plan.validate(db, id, &unit, self.change)?;
        plan.paths.sort_unstable();
        plan.paths.dedup();
        Ok(plan)
    }
}

impl TicketReservation {
    fn validate(
        &mut self,
        db: &Connection,
        id: &str,
        unit: &str,
        change: Change,
    ) -> Result<(), Box<dyn Error>> {
        match change {
            Change::Plan => {},
            Change::Assign => {
                check(db, id, unit, &self.reserved_paths(), &self.roots, false)?;
                let needs = self
                    .paths
                    .iter()
                    .filter(|p| p.1 == ReservationRole::RecordedNeed)
                    .map(|p| p.0.clone())
                    .collect();
                check(db, id, unit, &needs, &[], true)?;
            },
            Change::Update { previous, release } => {
                let held = previous.reserved_paths();
                let added = self
                    .reserved_paths()
                    .into_iter()
                    .filter(|p| {
                        !held.contains(p)
                            && !previous.roots.iter().any(|root| paths::under(p, root))
                    })
                    .collect();
                check(db, id, unit, &added, &[], false)?;
                if !release {
                    self.paths.extend(previous.paths.into_iter().filter(|p| {
                        matches!(
                            p.1,
                            ReservationRole::ReferenceUpdate | ReservationRole::CheckpointEdit
                        )
                    }));
                }
            },
        }
        Ok(())
    }
}

fn check(
    db: &Connection,
    id: &str,
    unit: &str,
    paths: &HashSet<String>,
    roots: &[String],
    same: bool,
) -> Result<(), Box<dyn Error>> {
    if paths.is_empty() && roots.is_empty() {
        return Ok(());
    }
    let roots = roots.iter().map(String::as_str).collect::<Vec<_>>();
    let mut q=db.prepare("SELECT t.id,r.plan FROM tickets t LEFT JOIN ticket_reservations r ON r.ticket=t.id
        WHERE t.state IN ('assigned','checkpointed') AND t.id<>?1 AND (?2 OR t.unit<>?3) ORDER BY t.created_at,t.id")?;
    let mut rows = q.query((id, same, unit))?;
    while let Some(row) = rows.next()? {
        let holder: String = row.get(0)?;
        let encoded = row
            .get::<_, Option<String>>(1)?
            .ok_or_else(|| format!("{holder}: missing saved reservation"))?;
        let held: TicketReservation = serde_json::from_str(&encoded)?;
        let mut overlap = held
            .into_open_reservations()
            .overlaps(paths, &roots)
            .into_iter()
            .collect::<Vec<_>>();
        if !overlap.is_empty() {
            overlap.sort_unstable();
            return Err(Refusal::Overlap {
                paths: overlap,
                holder,
            }
            .into());
        }
    }
    Ok(())
}

impl TicketReservation {
    fn proposal(
        &mut self,
        db: &Connection,
        source: &mut FindingSource<'_>,
        id: &str,
        ids: &str,
        queued: bool,
        base: &str,
    ) -> Result<(), Box<dyn Error>> {
        let mut query=db.prepare("SELECT j.value,h.path,h.kind,h.before,h.after FROM json_each(?) j LEFT JOIN held_findings h ON h.finding_id=j.value ORDER BY j.key")?;
        let mut rows = query.query([ids])?;
        let mut findings = Vec::new();
        while let Some(row) = rows.next()? {
            let Some(path) = row.get::<_, Option<String>>(1)? else {
                return Err(Refusal::Invalid(format!("{id}: findings cannot be read")).into());
            };
            findings.push((
                row.get::<_, String>(0)?,
                path,
                FindingEdit {
                    kind:   row.get::<_, String>(2)?.into(),
                    before: row.get(3)?,
                    after:  row.get(4)?,
                },
            ));
        }
        if findings.is_empty() {
            return Err(Refusal::Invalid(format!("{id}: findings cannot be read")).into());
        }
        let mut moves = Vec::new();
        let mut destinations = Vec::new();
        let classifiers = findings
            .iter()
            .any(|(_, _, edit)| matches!(edit.kind, FindingKind::Rename | FindingKind::Restructure))
            .then(RenameClassifiers::new)
            .transpose()?;
        for (identity, path, edit) in findings {
            self.paths
                .push(ReservedPath(path.clone(), ReservationRole::Source));
            let Some(classifiers) = &classifiers else {
                continue;
            };
            destinations.extend(classifiers.split_destinations(&path, &edit)?);
            match RenameIntent::read(&path, &edit) {
                RenameIntent::Unparsed => {
                    return Err(Refusal::Invalid(format!(
                        "{identity}: cannot parse all file renames in {path}"
                    ))
                    .into());
                },
                RenameIntent::FileMoves(plan) => moves.push(plan),
                _ => match classifiers.classify(&path, &edit)? {
                    FindingChange::ModuleOwners => {
                        self.names
                            .push(rename_classifiers::module_name(&path).to_owned());
                        self.attributes = PathAttributes::Scan;
                    },
                    FindingChange::QualifiedRename { old } => self.names.push(old.to_owned()),
                    _ => {},
                },
            }
        }
        let reused = FileRenamePlan::reused_paths(&moves)
            .into_iter()
            .collect::<Vec<_>>();
        if !reused.is_empty() {
            return Err(Refusal::Invalid(format!(
                "paths used in more than one file rename: {}",
                reused.join(", ")
            ))
            .into());
        }
        for moved in moves.iter().flat_map(FileRenamePlan::moves) {
            self.names
                .push(rename_classifiers::stem(&moved.old).to_owned());
            self.attributes = PathAttributes::Scan;
            self.paths
                .push(ReservedPath(moved.old.clone(), ReservationRole::Source));
            self.moves
                .push(ReservedMove(moved.old.clone(), moved.new.clone()));
            destinations.push(moved.new.clone());
        }
        let mut needs=db.prepare("SELECT path FROM finding_needs WHERE finding_id IN (SELECT value FROM json_each(?1))
          UNION SELECT path FROM blocked_finding_needs WHERE ?2 AND finding_id IN (SELECT value FROM json_each(?1))")?;
        for path in needs.query_map((ids, queued), |r| r.get(0))? {
            self.paths
                .push(ReservedPath(path?, ReservationRole::RecordedNeed));
        }
        self.reserve_destinations(source, base, destinations)
    }

    fn reserve_destinations(
        &mut self,
        source: &mut FindingSource<'_>,
        base: &str,
        destinations: Vec<String>,
    ) -> Result<(), Box<dyn Error>> {
        if destinations.is_empty() {
            return Ok(());
        }
        let head;
        let base = if base.is_empty() {
            let CommitResolution::Resolved(commit) = source.resolve_commit("HEAD")? else {
                return Err("cannot resolve HEAD for reservation destinations".into());
            };
            head = commit.clone();
            head.as_str()
        } else {
            base
        };
        for path in destinations {
            let prefix = format!("{}/", path.trim_end_matches('/'));
            let exists = source.blob(base, &path)?.is_some()
                || matches!(source.tree(base)?,TreeBlobs::Listed(entries) if entries.range(prefix.clone()..).next().is_some_and(|(key,_)|key.starts_with(&prefix)));
            self.paths.push(ReservedPath(
                path,
                if exists {
                    ReservationRole::ExistingDestination
                } else {
                    ReservationRole::NewDestination
                },
            ));
        }
        Ok(())
    }

    fn references(
        &mut self,
        source: &mut FindingSource<'_>,
        commits: &BTreeSet<String>,
        class: NameWordClass,
    ) -> Result<(), Box<dyn Error>> {
        self.names.sort_unstable();
        self.names.dedup();
        let mut words = self
            .names
            .iter()
            .map(|n| (n.clone(), SearchFiles::RustAndMarkdown))
            .collect::<Vec<_>>();
        if self.attributes == PathAttributes::Scan {
            words.push(("path".into(), SearchFiles::Rust));
        }
        if words.is_empty() {
            return Ok(());
        }
        let mut search = NameSearch::new(words, class)?;
        let mut paths = HashSet::new();
        for commit in commits.iter().filter(|c| !c.is_empty()) {
            search.scan(source, commit, |_, _, path, _| {
                paths.insert(path.to_owned());
            })?;
        }
        self.paths.extend(
            paths
                .into_iter()
                .map(|p| ReservedPath(p, ReservationRole::ReferenceUpdate)),
        );
        Ok(())
    }
}
