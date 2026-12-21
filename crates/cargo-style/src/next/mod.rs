//! Select one unit's next ticket without writing the ledger.

pub(crate) mod checkpoint;
mod constants;
mod decision_staff;
mod decision_work;
mod decisions;
mod follow;
mod follow_memo;
mod follow_ticket;
mod phase_data;
mod reply;
mod selection;
mod state;
mod sync;
#[cfg(test)]
mod sync_fault_tests;
mod take;
mod worktree;

pub(crate) use constants::SUBCOMMAND;
pub(crate) use follow_ticket::TicketFollow;
pub(crate) use phase_data::PhaseDataFailure;
pub(crate) use selection::run;
