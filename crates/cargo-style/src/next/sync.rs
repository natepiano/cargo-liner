//! Observe main and the unit's sync state.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::fmt::Write as _;

use serde::Serialize;

use super::reply::Effect;
use super::reply::NextOutcome;
use super::state::NextState;
use super::state::PendingSync;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::ledger_read::tickets::StoredTicket;
use crate::queue::reply::TicketKind;

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum MainChanges {
    Known { paths: BTreeSet<String> },
    Unknown { reason: String },
    Unread,
}

pub(super) struct TicketSyncWait {
    reason: String,
}

impl From<TicketSyncWait> for NextOutcome {
    fn from(wait: TicketSyncWait) -> Self { Self::sync_wait(0, wait.reason) }
}

impl MainChanges {
    pub(super) fn read(
        source: &mut FindingSource<'_>,
        main: &CommitResolution,
        synced: &str,
    ) -> Self {
        let CommitResolution::Resolved(pushed) = main else {
            return Self::Unknown {
                reason: "branch point cannot be resolved".to_owned(),
            };
        };
        let mut read = || -> Result<BTreeSet<String>, FindingSourceFailure> {
            if source.is_ancestor(pushed, synced)? {
                return Ok(BTreeSet::new());
            }
            if !source.is_ancestor(synced, pushed)? {
                return Err(FindingSourceFailure::History(
                    "synced tip is not an ancestor of main".to_owned(),
                ));
            }
            source.touched_since(synced, pushed)
        };
        match read() {
            Ok(paths) => Self::Known { paths },
            Err(error) => Self::Unknown {
                reason: crate::error_chain(&error),
            },
        }
    }

    pub(super) fn moved(&self) -> bool {
        matches!(self, Self::Known { paths } if !paths.is_empty())
    }

    pub(super) fn ticket_wait(
        &self,
        kind: TicketKind,
        member: &str,
        rule: &str,
        files: &[String],
    ) -> Option<TicketSyncWait> {
        if kind == TicketKind::Structure {
            return None;
        }
        let Self::Known { paths } = self else {
            return None;
        };
        let paths: Vec<_> = paths
            .iter()
            .filter(|path| files.contains(path))
            .map(String::as_str)
            .collect();
        if paths.is_empty() {
            return None;
        }
        let mut message = paths[..paths.len().min(3)].join(", ");
        if paths.len() > 3 {
            let _ = write!(message, " +{}", paths.len() - 3);
        }
        let label = ticket_label(kind, member, rule);
        Some(TicketSyncWait {
            reason: format!("{label}: main touched {message}"),
        })
    }
}

pub(super) fn unsynced_changes(
    source: &FindingSource<'_>,
    unit: &CommitResolution,
    synced: &str,
) -> Result<HashMap<String, String>, FindingSourceFailure> {
    match unit {
        CommitResolution::Resolved(base) => source.changes_since(synced, base),
        CommitResolution::Unresolved => Ok(HashMap::new()),
    }
}

pub(super) fn resume_or_wait(
    state: &NextState,
    main: &CommitResolution,
    changes: &MainChanges,
    assigned: &[&StoredTicket],
    effects: &mut Vec<Effect>,
) -> Result<Option<NextOutcome>, FindingSourceFailure> {
    let mut pending = &state.pending_sync;
    let concurrent = state.open_tickets > 1 || assigned.len() > 1;
    if concurrent
        && let PendingSync::Target(target) = pending
        && FindingSource::worktree_contains(&state.worktree, target.trim())?
    {
        effects.push(Effect::DeletePendingSync);
        pending = &PendingSync::Absent;
    }

    let mut wait = "";
    if concurrent
        && !assigned.is_empty()
        && changes.moved()
        && let CommitResolution::Resolved(pushed) = main
        && !FindingSource::worktree_contains(&state.worktree, pushed)?
    {
        effects.push(Effect::WritePendingSync {
            target: pushed.clone(),
        });
        wait = "main moved while tickets are assigned";
    } else if concurrent && matches!(pending, PendingSync::Target(_)) {
        wait = "queued main sync";
    }

    let unit = &state.queue.unit.staff_id;
    if let Some(ticket) = assigned
        .first()
        .filter(|_| assigned.len() >= state.open_tickets)
    {
        effects.push(Effect::ClearSyncWait { unit: unit.clone() });
        return Ok(Some(NextOutcome::Resume {
            ticket: ticket.id.clone(),
        }));
    }
    if wait.is_empty() {
        return Ok(None);
    }
    effects.push(Effect::WaitForSync { unit: unit.clone() });
    Ok(Some(NextOutcome::sync_wait(0, wait.to_owned())))
}

pub(super) fn ticket_label(kind: TicketKind, member: &str, rule: &str) -> String {
    [kind.name(), member, rule]
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
