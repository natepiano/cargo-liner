//! Select one unit's next ticket without writing the ledger.

mod checkpoint;
mod constants;
mod decision_staff;
mod decision_work;
mod decisions;
mod follow;
mod reply;
mod selection;
mod state;
mod sync;
mod take;
mod worktree;

pub(crate) use constants::SUBCOMMAND;
pub(crate) use selection::run;
