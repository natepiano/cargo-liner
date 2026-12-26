//! Read the production inputs for one refill.

use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;

use crate::queue::request::QueueError;
use crate::queue::state;
use crate::queue::state::Board;
use crate::queue::state::QueueState;

#[derive(Deserialize)]
pub(super) struct NextState {
    #[serde(flatten)]
    pub(super) queue:            QueueState,
    pub(super) open_tickets:     usize,
    pub(super) worktree:         PathBuf,
    #[serde(default)]
    pub(super) pending_sync:     PendingSync,
    #[serde(default)]
    pub(super) proposals_folder: ProposalsFolder,
    #[serde(default)]
    pub(super) production_id:    String,
    /// The catalog rule names of `mechanical_classes.toml`.
    pub(super) mechanical_rules: BTreeSet<String>,
    board_pass:                  BoardPass,
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
pub(super) enum ProposalsFolder {
    Configured(PathBuf),
    #[default]
    Absent,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum BoardPass {
    /// The second board can be unavailable until the caller commits the wait.
    First(Board),
    AfterWait,
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
pub(super) enum PendingSync {
    Target(String),
    #[default]
    Absent,
}

impl NextState {
    pub(super) fn read(path: &Path, unit: &str) -> Result<Self, QueueError> {
        let state: Self = state::read_state(path)?;
        state.queue.check_unit(unit)?;
        Ok(state)
    }

    pub(super) fn boards(&self) -> impl Iterator<Item = (usize, &Board)> {
        let current = &self.queue.board;
        let (second, start) = match &self.board_pass {
            BoardPass::First(board) => (board, 0),
            BoardPass::AfterWait => (current, 1),
        };
        [current, second].into_iter().enumerate().skip(start)
    }
}
