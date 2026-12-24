//! Read open ticket footprints and check a possible successor.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::path::Path;

use rusqlite::Connection;

use super::constants::WORKSPACE_BUILD_INPUTS;
use super::reply::NextOutcome;
use super::worktree::WorktreeEnd;
use crate::error_chain;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::footprint;
use crate::footprint::TicketReservation;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::tickets::StoredTicket;
use crate::ledger_read::tickets::TicketState;
use crate::queue::reply::TicketKind;
use crate::queue::request::QueueError;
use crate::tip_view;

pub(super) struct OpenTicketFootprints(Vec<WaitingCheckpoint>);

pub(super) struct WaitingCheckpoint {
    id:     String,
    commit: String,
    files:  HashSet<String>,
    crates: Vec<String>,
}

pub(super) struct CheckpointWait {
    ticket:     String,
    checkpoint: String,
    reason:     String,
}

impl From<CheckpointWait> for NextOutcome {
    fn from(wait: CheckpointWait) -> Self {
        Self::MergeWait {
            ticket:     wait.ticket,
            checkpoint: wait.checkpoint,
            reason:     wait.reason,
            families:   Vec::new(),
        }
    }
}

#[derive(Clone, Copy)]
enum CheckpointAdmission {
    ExactTip,
    Ancestor,
}

impl OpenTicketFootprints {
    pub(super) fn read(
        connection: &Connection,
        source: &mut FindingSource<'_>,
        open: &[StoredTicket],
        unit: &CommitResolution,
        synced: &CommitResolution,
        branch: &str,
    ) -> Result<Self, QueueError> {
        let assigned = open
            .iter()
            .any(|ticket| ticket.state == TicketState::Assigned);
        let admission = if assigned || open.len() > 1 {
            CheckpointAdmission::Ancestor
        } else {
            CheckpointAdmission::ExactTip
        };
        open.iter()
            .map(|ticket| {
                WaitingCheckpoint::read(connection, source, ticket, unit, synced, branch, admission)
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    pub(super) fn first(&self) -> Option<&WaitingCheckpoint> { self.0.first() }

    pub(super) fn check(&self, files: &[String]) -> Result<Option<CheckpointWait>, QueueError> {
        if self.0.is_empty() {
            return Ok(None);
        }
        if files.is_empty() {
            return Err(footprint_error("empty selected footprint"));
        }
        let selected: HashSet<_> = files.iter().cloned().collect();
        for ticket in &self.0 {
            let overlap = overlap(&ticket.files, &selected, &ticket.crates)?;
            if !overlap.is_empty() {
                return Ok(Some(ticket.block(format!("overlap: {}", joined(overlap)))));
            }
        }
        Ok(None)
    }
}

impl WaitingCheckpoint {
    fn read(
        connection: &Connection,
        source: &mut FindingSource<'_>,
        ticket: &StoredTicket,
        unit: &CommitResolution,
        synced: &CommitResolution,
        branch: &str,
        admission: CheckpointAdmission,
    ) -> Result<Self, QueueError> {
        let revision = if ticket.checkpoint.is_empty() {
            branch
        } else {
            &ticket.checkpoint
        };
        let CommitResolution::Resolved(commit) = source.resolve_commit(revision)? else {
            return Err(footprint_error(&format!("cannot resolve {revision}")));
        };
        let commit = commit.clone();
        let CommitResolution::Resolved(base) = unit else {
            return Err(footprint_error("unit branch has no tip"));
        };
        if (matches!(admission, CheckpointAdmission::ExactTip) && base != &commit)
            || !source.is_ancestor(&commit, base)?
        {
            return Err(footprint_error(
                "unit branch is not at the waiting checkpoint",
            ));
        }
        if ticket.base.is_empty() {
            return Err(footprint_error("waiting base footprint cannot be proved"));
        }
        let files = if ticket.kind == TicketKind::Proposal {
            let reservation = TicketReservation::read(connection, &ticket.id)?;
            let mut paths = reservation.reserved_paths();
            let mut commits = BTreeSet::from([commit.as_str(), ticket.base.as_str()]);
            if let CommitResolution::Resolved(tip) = synced {
                let _ = commits.insert(tip);
            }
            reservation.add_references(source, commits, &mut paths)?;
            paths
        } else {
            ticket.files.iter().cloned().collect()
        };
        if files.is_empty() {
            return Err(footprint_error("empty waiting footprint"));
        }
        let mut crates = source
            .tip(&commit)?
            .crates()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if let CommitResolution::Resolved(tip) = synced
            && tip != &commit
        {
            crates.extend(source.tip(tip)?.crates().map(str::to_owned));
        } else if matches!(synced, CommitResolution::Unresolved) {
            return Err(footprint_error("no synced tip; run set-tip first"));
        }
        crates.sort_unstable_by_key(|path| (Reverse(path.len()), path.clone()));
        crates.dedup();
        let _ = protected(&files, &crates)?;
        Ok(Self {
            id: ticket.id.clone(),
            commit,
            files,
            crates,
        })
    }

    pub(super) fn wait(&self, reason: String) -> NextOutcome { self.block(reason).into() }

    pub(super) fn block(&self, reason: String) -> CheckpointWait {
        CheckpointWait {
            ticket: self.id.clone(),
            checkpoint: self.commit.clone(),
            reason,
        }
    }
}

pub(super) struct AssignedPipelineBlock<'a> {
    ticket: &'a StoredTicket,
    reason: String,
}

impl From<AssignedPipelineBlock<'_>> for NextOutcome {
    fn from(block: AssignedPipelineBlock<'_>) -> Self {
        Self::merge_wait(&block.ticket.id, &block.ticket.checkpoint, block.reason)
    }
}

pub(super) fn check_assigned<'a>(
    connection: &Connection,
    source: &mut FindingSource<'_>,
    assigned: &[&'a StoredTicket],
    synced: &CommitResolution,
    style_branch: &str,
    staff_id: &str,
    worktree: &Path,
) -> Result<(), AssignedPipelineBlock<'a>> {
    for &ticket in assigned {
        TicketReservation::read(connection, &ticket.id)
            .map_err(QueueError::from)
            .and_then(|_| check_pairs(connection, source, synced, style_branch, staff_id, worktree))
            .map_err(|error| AssignedPipelineBlock {
                ticket,
                reason: format!("footprint unknown: {}", error_chain(&error)),
            })?;
    }
    Ok(())
}

fn check_pairs(
    connection: &Connection,
    source: &mut FindingSource<'_>,
    synced: &CommitResolution,
    style_branch: &str,
    staff_id: &str,
    worktree: &Path,
) -> Result<(), QueueError> {
    let mut statement = connection.prepare(
        "SELECT p.predecessor,p.ticket FROM ticket_predecessors p
         JOIN tickets t ON t.id=p.ticket JOIN tickets prior ON prior.id=p.predecessor
         WHERE t.unit=?1 AND t.state<>'dropped' AND prior.state<>'dropped'
         AND (t.state IN ('assigned','checkpointed') OR prior.state IN ('assigned','checkpointed'))",
    ).map_err(LedgerReadFailure::from)?;
    let mut rows = statement
        .query([staff_id])
        .map_err(LedgerReadFailure::from)?;
    while let Some(row) = rows.next().map_err(LedgerReadFailure::from)? {
        let predecessor: String = row.get(0).map_err(LedgerReadFailure::from)?;
        let successor: String = row.get(1).map_err(LedgerReadFailure::from)?;
        let previous = StoredTicket::by_id(connection, &predecessor)?;
        let current = StoredTicket::by_id(connection, &successor)?;
        check_pair(
            connection,
            source,
            synced,
            style_branch,
            &previous,
            &current,
            worktree,
        )
        .map_err(|error| {
            footprint_error(&format!(
                "{successor}: waiting for merge: {predecessor}; footprint check: {}",
                error_chain(&error)
            ))
        })?;
    }
    Ok(())
}

struct PipelineFootprint {
    reservation: TicketReservation,
    paths:       HashSet<String>,
    end:         String,
}

fn check_pair(
    connection: &Connection,
    source: &mut FindingSource<'_>,
    synced: &CommitResolution,
    style_branch: &str,
    previous: &StoredTicket,
    current: &StoredTicket,
    worktree: &Path,
) -> Result<(), QueueError> {
    let CommitResolution::Resolved(synced) = synced else {
        return Err(footprint_error("no synced tip; run set-tip first"));
    };
    let style = if style_branch.is_empty() {
        CommitResolution::Unresolved
    } else {
        let tip = source.resolve_commit(style_branch)?.clone();
        if tip == CommitResolution::Unresolved {
            return Err(footprint_error(&format!("cannot resolve {style_branch}")));
        }
        tip
    };
    let mut waiting = pipeline_footprint(connection, source, previous)?;
    let mut selected = pipeline_footprint(connection, source, current)?;
    let mut tips = BTreeSet::from([
        synced.as_str(),
        waiting.end.as_str(),
        selected.end.as_str(),
        &previous.base,
        &current.base,
    ]);
    if let CommitResolution::Resolved(tip) = &style {
        let _ = tips.insert(tip);
    }
    waiting
        .reservation
        .add_references(source, tips.iter().copied(), &mut waiting.paths)?;
    selected
        .reservation
        .add_references(source, tips.iter().copied(), &mut selected.paths)?;
    let mut crates = Vec::new();
    for tip in tips {
        crates.extend(source.tip(tip)?.crates().map(str::to_owned));
    }
    let waiting_end = waiting.worktree_end(previous, worktree)?;
    let selected_end = selected.worktree_end(current, worktree)?;
    waiting.add_changed_paths(connection, source, previous, &style, &waiting_end)?;
    selected.add_changed_paths(connection, source, current, &style, &selected_end)?;
    for end in [&waiting_end, &selected_end] {
        let WorktreeEnd::Snapshot(snapshot) = end else {
            continue;
        };
        let mut source = snapshot.source()?;
        let commit = snapshot.commit.as_str();
        waiting
            .reservation
            .add_references(&mut source, [commit], &mut waiting.paths)?;
        selected
            .reservation
            .add_references(&mut source, [commit], &mut selected.paths)?;
        crates.extend(source.tip(commit)?.crates().map(str::to_owned));
    }
    crates.sort_unstable_by_key(|path| Reverse(path.len()));
    let mut overlap = overlap(&waiting.paths, &selected.paths, &crates)?;
    overlap.extend(waiting.reservation.crate_overlaps(
        &selected.reservation,
        &waiting.paths,
        &selected.paths,
    ));
    if !overlap.is_empty() {
        return Err(footprint_error(&format!("overlap: {}", joined(overlap))));
    }
    Ok(())
}

fn pipeline_footprint(
    connection: &Connection,
    source: &mut FindingSource<'_>,
    ticket: &StoredTicket,
) -> Result<PipelineFootprint, QueueError> {
    if ticket.base.is_empty()
        || matches!(
            ticket.state,
            TicketState::Checkpointed | TicketState::Merged
        ) && ticket.checkpoint.is_empty()
    {
        return Err(footprint_error(&format!(
            "{}: footprint has no base or checkpoint",
            ticket.id
        )));
    }
    let end = if ticket.checkpoint.is_empty() {
        let CommitResolution::Resolved(tip) = source.resolve_commit(&ticket.branch)? else {
            return Err(footprint_error(&format!(
                "cannot resolve {}",
                ticket.branch
            )));
        };
        tip.clone()
    } else {
        ticket.checkpoint.clone()
    };
    let reservation = TicketReservation::read(connection, &ticket.id)?;
    let paths = reservation.reserved_paths();
    Ok(PipelineFootprint {
        reservation,
        paths,
        end,
    })
}

impl PipelineFootprint {
    fn worktree_end(&self, ticket: &StoredTicket, path: &Path) -> Result<WorktreeEnd, QueueError> {
        if ticket.state == TicketState::Assigned {
            return Ok(WorktreeEnd::read(
                path,
                &ticket.branch,
                &self.end,
                &self.paths,
            )?);
        }
        Ok(WorktreeEnd::Committed)
    }

    fn add_changed_paths(
        &mut self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        ticket: &StoredTicket,
        style: &CommitResolution,
        end: &WorktreeEnd,
    ) -> Result<(), QueueError> {
        let mut excluded = BTreeSet::new();
        for checkpoint in ticket.predecessor_commits(connection)? {
            if source.is_ancestor(&checkpoint, &self.end)? {
                let _ = excluded.insert(checkpoint);
            }
        }
        if let CommitResolution::Resolved(tip) = style {
            let _ = excluded.insert(tip.clone());
        }
        let changed_paths = match end {
            WorktreeEnd::Committed => {
                source.ticket_changed_paths(&ticket.base, &self.end, &excluded)?
            },
            WorktreeEnd::Snapshot(snapshot) => snapshot.source()?.ticket_changed_paths(
                &ticket.base,
                &snapshot.commit,
                &excluded,
            )?,
        };
        self.paths.extend(changed_paths);
        Ok(())
    }
}

pub(crate) fn overlap(
    waiting: &HashSet<String>,
    selected: &HashSet<String>,
    crates: &[String],
) -> Result<BTreeSet<String>, QueueError> {
    let protects_waiting = protected(waiting, crates)?;
    let protects_selected = protected(selected, crates)?;
    Ok(waiting
        .intersection(&protects_selected)
        .chain(selected.intersection(&protects_waiting))
        .cloned()
        .collect())
}

fn protected(files: &HashSet<String>, crates: &[String]) -> Result<HashSet<String>, QueueError> {
    let mut protected = files.clone();
    protected.extend(WORKSPACE_BUILD_INPUTS.iter().copied().map(str::to_owned));
    for path in files
        .iter()
        .filter(|path| !WORKSPACE_BUILD_INPUTS.contains(&path.as_str()))
    {
        let Some(member) = crates.iter().find(|member| footprint::under(path, member)) else {
            if tip_view::is_rust_path(path) {
                return Err(footprint_error(&format!("unknown crate for {path}")));
            }
            continue;
        };
        if path == member {
            return Err(footprint_error(&format!(
                "directory footprint cannot be proved for {path}"
            )));
        }
        for name in ["Cargo.toml", "build.rs"] {
            let _ = protected.insert(if member == "." {
                name.to_owned()
            } else {
                format!("{member}/{name}")
            });
        }
    }
    Ok(protected)
}

fn joined(paths: BTreeSet<String>) -> String { paths.into_iter().collect::<Vec<_>>().join(", ") }

fn footprint_error(message: &str) -> QueueError {
    FindingSourceFailure::History(message.to_owned()).into()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::overlap;
    use crate::next::constants::WORKSPACE_BUILD_INPUTS;
    use crate::queue::request::QueueError;

    const SOURCE: &str = "crates/alpha/src/lib.rs";
    const DESTINATION: &str = "crates/alpha/src/moved.rs";
    const DOCUMENT: &str = "docs/style/names.md";

    #[test]
    fn checkpoint_build_inputs_and_rename_paths_block_in_both_directions() -> Result<(), QueueError>
    {
        let crates = ["crates/alpha".to_owned(), "crates/beta".to_owned()];
        let endpoints = HashSet::from([SOURCE.to_owned(), DESTINATION.to_owned()]);
        let blocked = [
            SOURCE,
            DESTINATION,
            "crates/alpha/Cargo.toml",
            "crates/alpha/build.rs",
        ];
        for path in blocked
            .into_iter()
            .chain(WORKSPACE_BUILD_INPUTS.iter().copied())
        {
            let files = HashSet::from([path.to_owned()]);
            assert!(
                overlap(&endpoints, &files, &crates)?.contains(path),
                "{path}"
            );
            assert!(
                overlap(&files, &endpoints, &crates)?.contains(path),
                "{path}"
            );
        }
        for path in [
            "crates/alpha/src/other.rs",
            "crates/beta/src/lib.rs",
            DOCUMENT,
        ] {
            let files = HashSet::from([path.to_owned()]);
            assert!(overlap(&endpoints, &files, &crates)?.is_empty(), "{path}");
            assert!(overlap(&files, &endpoints, &crates)?.is_empty(), "{path}");
        }
        let document = HashSet::from([DOCUMENT.to_owned()]);
        assert!(overlap(&document, &document, &crates)?.contains(DOCUMENT));
        let unknown = HashSet::from(["unknown/file.rs".to_owned()]);
        assert!(overlap(&endpoints, &unknown, &crates).is_err());
        Ok(())
    }
}
