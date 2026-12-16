//! Read the production inputs for one refill.

use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;
use sha2::Digest as _;
use sha2::Sha256;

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
    #[serde(default)]
    second_board:                SecondBoard,
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
pub(super) enum ProposalsFolder {
    Configured(PathBuf),
    #[default]
    Absent,
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
enum SecondBoard {
    Read(Board),
    #[default]
    ReuseFirst,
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

    pub(super) const fn refreshed_board(&self) -> &Board {
        match &self.second_board {
            SecondBoard::Read(board) => board,
            SecondBoard::ReuseFirst => &self.queue.board,
        }
    }
}

#[derive(Deserialize)]
struct AnswerBoards<'a> {
    #[serde(borrow)]
    board:        &'a RawValue,
    #[serde(borrow)]
    second_board: Option<&'a RawValue>,
}

/// Hash both boards without clear reservations. Keep the rest of the request byte for byte.
pub(super) fn answer_digest(bytes: &[u8]) -> Option<[u8; 32]> {
    let boards: AnswerBoards<'_> = serde_json::from_slice(bytes).ok()?;
    let mut boards = [boards.second_board, Some(boards.board)];
    boards.sort_unstable_by_key(|board| board.map_or(usize::MAX, board_address));

    let mut digest = Sha256::new();
    let mut end = 0;
    for board in boards.into_iter().flatten() {
        // RawValue borrows the board JSON from the original request.
        let start = board_address(board).checked_sub(bytes.as_ptr().addr())?;
        digest.update(bytes.get(end..start)?);
        hash_board(board, &mut digest)?;
        end = start + board.get().len();
    }
    digest.update(bytes.get(end..)?);
    Some(digest.finalize().into())
}

fn board_address(board: &RawValue) -> usize { board.get().as_ptr().addr() }

fn hash_board(board: &RawValue, digest: &mut Sha256) -> Option<()> {
    let text = board.get();
    // Check the board schema before removing fields from the key.
    let input: Board = serde_json::from_str(text).ok()?;
    match input {
        Board::Available { .. } => {
            let mut value: Value = serde_json::from_str(text).ok()?;
            let reservations = value.get_mut("reservations")?.as_array_mut()?;
            reservations.retain(|reservation| reservation["edit_blocking_status"] != "clear");
            digest.update(serde_json::to_vec(&value).ok()?);
        },
        Board::Unavailable { .. } => digest.update(text),
    }
    Some(())
}
