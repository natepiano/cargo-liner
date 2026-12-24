// saved state preparation
/// The refusal of an edit whose hook did not get the saved state inside its time limit.
pub(super) const SAVED_STATE_PREPARATION_MESSAGE: &str = "cargo-berth prepares its saved state after an update. This edit was not made. Try the edit again.";

// unfinished check of a Bash call
/// The Bash hook appended a record, and then did not get a lock or the earlier claims that it
/// needs.
pub(super) const UNFINISHED_CHECK_SUMMARY: &str =
    "cargo-berth changed the ledger, but it did not finish the check of this Bash call.";
pub(super) const UNFINISHED_CHECK_DETAIL: &str = "The check could not get some of its data. The next Bash call checks the changed files again. Run `cargo-berth board --json` to read the current reservations.";
/// The Bash hook did not get a lock that it needs, and the last store of the saved state failed.
pub(super) const UNSAVED_STATE_SUMMARY: &str =
    "cargo-berth did not check this Bash call. Its last store of the saved state failed.";
pub(super) const UNSAVED_STATE_DETAIL: &str = "The last write of the file replay-checkpoint.json in the cargo-berth folder of the common Git directory failed. Until a write succeeds, each cargo-berth process can read the complete journal. Examine the free disk space and the permissions of that folder. The next Bash call checks the changed files again.";

// worktree administration
/// The file in each entry of the common `worktrees` directory that names the worktree folder.
pub(super) const WORKTREE_FOLDER_FILE: &str = "gitdir";
