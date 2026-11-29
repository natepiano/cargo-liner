//! Check file reservations and changes in other worktrees.

use std::collections::HashSet;

use rusqlite::Connection;

use super::reply::HolderKind;
use super::state::EditBlockingStatus;
use super::state::QueueState;
use super::state::Reservation;
use crate::footprint::OpenTicketReservations;
use crate::ledger_read::LedgerReadFailure;
use crate::tip_view;

pub(crate) enum FileAvailability {
    Free,
    Held(HolderKind),
}

pub(crate) struct BusyFiles<'a> {
    worktrees: HashSet<&'a str>,
    tickets:   OpenTicketReservations,
    board:     &'a [Reservation],
}

impl<'a> BusyFiles<'a> {
    pub(crate) fn read(
        connection: &Connection,
        state: &'a QueueState,
        board: &'a [Reservation],
    ) -> Result<Self, LedgerReadFailure> {
        let unit = &state.unit.staff_id;
        let worktrees = state
            .unit_file_holders
            .iter()
            .filter(|(holder, _)| *holder != unit)
            .flat_map(|(_, paths)| paths.iter().map(String::as_str))
            .collect();
        Ok(Self {
            worktrees,
            tickets: OpenTicketReservations::read(connection, unit)?,
            board,
        })
    }

    pub(crate) fn availability(&self, path: &str) -> FileAvailability {
        if self.worktrees.contains(path) {
            return FileAvailability::Held(HolderKind::Worktree);
        }
        if self.tickets.contains(path) {
            return FileAvailability::Held(HolderKind::OpenTicket);
        }
        if self.board.iter().any(|item| item.blocks(path)) {
            return FileAvailability::Held(HolderKind::BoardReservation);
        }
        FileAvailability::Free
    }
}

impl Reservation {
    fn blocks(&self, path: &str) -> bool {
        matches!(self.edit_blocking_status, EditBlockingStatus::Blocking)
            && self.scopes.iter().any(|scope| {
                scope.strip_prefix("tree:").map_or_else(
                    || path == scope.strip_prefix("file:").unwrap_or(scope),
                    |root| tip_view::under(path, root.trim_end_matches('/')),
                )
            })
    }
}
