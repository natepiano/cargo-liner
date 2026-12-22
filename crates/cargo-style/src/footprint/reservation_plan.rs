//! Plan an assignment or a change to the paths of an open ticket.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::error::Error;
use std::path::Path;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::Row;
use serde_json::Value;
use serde_json::json;

use super::ReservedPath;
use super::TicketReservation;
use super::ledger_plan::Change;
use super::ledger_plan::PathAttributes;
use super::ledger_plan::PlanRequest;
use super::ledger_plan::ProposalEdits;
use super::ledger_plan::Refusal;
use super::ledger_plan::ReservationRole;
use super::ledger_plan::ReservedMove;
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

pub(crate) type ReservationRequest = PlanRequest<NameWordClass>;

impl ReservationRequest {
    pub(crate) fn read(self, db: &Connection, repo: &Path) -> Result<Value, Box<dyn Error>> {
        let revision = LedgerRevision::read(db)?;
        self.report(
            db,
            revision,
            |plan, id, row, base, commits, freed, word_class| {
                plan.search(
                    db,
                    repo,
                    row,
                    &ProposalSearch {
                        id,
                        base,
                        commits,
                        freed,
                        word_class,
                    },
                )
            },
        )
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
            yielded: vec![TicketReservation::relative(&path)?],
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
                let mut plan =
                    request.plan(db, |plan, id, row, base, commits, freed, word_class| {
                        plan.search(
                            db,
                            repo,
                            row,
                            &ProposalSearch {
                                id,
                                base,
                                commits,
                                freed,
                                word_class,
                            },
                        )
                    })?;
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
}

struct ProposalSearch<'a> {
    id:         &'a str,
    base:       &'a str,
    commits:    BTreeSet<String>,
    freed:      HashSet<String>,
    word_class: NameWordClass,
}

impl TicketReservation {
    fn search(
        &mut self,
        db: &Connection,
        repo: &Path,
        row: &Row<'_>,
        search: &ProposalSearch<'_>,
    ) -> Result<(), Box<dyn Error>> {
        let mut source = FindingSource::open(repo)?;
        let edits = ProposalEdits::read(db, search.id, row, &search.freed)?;
        self.proposal(&mut source, edits, search.base)?;
        self.references(&mut source, &search.commits, search.word_class)
    }

    pub(crate) fn with_references(
        mut self,
        repo: &Path,
        commits: &[String],
    ) -> Result<Value, Box<dyn Error>> {
        if !commits.is_empty()
            && (!self.names.is_empty() || self.attributes == PathAttributes::Scan)
        {
            let mut source = FindingSource::open(repo)?;
            let mut paths = HashSet::new();
            self.add_references(&mut source, commits.iter().map(String::as_str), &mut paths)?;
            self.paths.extend(
                paths
                    .into_iter()
                    .map(|path| ReservedPath(path, ReservationRole::ReferenceUpdate)),
            );
            self.paths.sort_unstable();
            self.paths.dedup();
        }
        Ok(json!({"plan":self}))
    }

    pub(crate) fn complete_proposal(
        repo: &Path,
        input: Value,
        word_class: NameWordClass,
    ) -> Result<Value, Box<dyn Error>> {
        let (mut plan, edits, base, commits): (Self, ProposalEdits, String, BTreeSet<String>) =
            serde_json::from_value(input)?;
        let mut source = FindingSource::open(repo)?;
        if let Err(error) = plan.proposal(&mut source, edits, &base) {
            if let Some(Refusal::Invalid(reason)) = error.downcast_ref::<Refusal>() {
                return Ok(json!({"refused":reason}));
            }
            return Err(error);
        }
        plan.references(&mut source, &commits, word_class)?;
        plan.paths.sort_unstable();
        plan.paths.dedup();
        Ok(json!({"plan":plan}))
    }

    fn proposal(
        &mut self,
        source: &mut FindingSource<'_>,
        edits: ProposalEdits,
        base: &str,
    ) -> Result<(), Box<dyn Error>> {
        let findings = edits
            .findings
            .into_iter()
            .map(|[id, path, kind, before, after]| {
                (
                    id,
                    path,
                    FindingEdit {
                        kind: kind.into(),
                        before,
                        after,
                    },
                )
            })
            .collect::<Vec<_>>();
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
        self.paths.extend(
            edits
                .needs
                .into_iter()
                .map(|path| ReservedPath(path, ReservationRole::RecordedNeed)),
        );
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
