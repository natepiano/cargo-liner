// saved state preparation
/// The refusal of an edit whose hook did not get the saved state inside its time limit.
pub(super) const SAVED_STATE_PREPARATION_MESSAGE: &str = "cargo-berth prepares its saved state after an update. This edit was not made. Try the edit again.";

// worktree administration
/// The file in each entry of the common `worktrees` directory that names the worktree folder.
pub(super) const WORKTREE_FOLDER_FILE: &str = "gitdir";
