use std::time::Duration;

// bash baseline
/// A hook moves this Git file before the first comparison for the checkout identity.
pub(super) const BASELINE_FILE: &str = "cargo-berth-bash.json";

// edit notices
pub(super) const BYPASS_SYSTEM_MESSAGE: &str =
    "CARGO_BERTH_BYPASS=1 skipped cargo-berth for this edit.";
pub(super) const FAIL_OPEN_SYSTEM_MESSAGE: &str = "cargo-berth could not establish edit safety.";

// git references
/// The directories under the common Git directory that hold branches and remote branches.
pub(super) const BRANCH_DIRECTORIES: [&str; 2] = ["refs/heads", "refs/remotes"];
/// The other common Git files that hold references, in both reference formats.
pub(super) const REFERENCE_FILES: [&str; 2] = ["packed-refs", REFERENCE_TABLE_LIST];
/// The list of the reference tables of one Git directory, in the reftable format.
pub(super) const REFERENCE_TABLE_LIST: &str = "reftable/tables.list";

// holder notices
pub(super) const HOLDER_UNREAD_NOTICE_HEADING: &str =
    "cargo-berth could not check another worktree.";
pub(super) const UNCOVERED_WORK_NOTICE_HEADING: &str =
    "cargo-berth found work in another worktree.";

// quiet answer
/// The longest time one quiet answer stands without a complete check.
pub(super) const NOTE_LIFETIME: Duration = Duration::from_mins(5);

// reader files
/// The prefix every remembered quiet answer carries, a temporary file included.
pub(super) const QUIET_NOTE_FILE_PREFIX: &str = "hook-quiet-";
/// The suffix every published file of one reader carries.
pub(super) const READER_FILE_SUFFIX: &str = ".json";
/// The name of the record of the repository. A record of a reader has a hash here.
pub(super) const REPOSITORY_RECORD_NAME: &str = "repository";
/// The prefix every told-record file carries, a temporary one included.
pub(super) const TOLD_RECORD_FILE_PREFIX: &str = "hook-told-";

// saved state preparation
/// The refusal of an edit whose hook did not get the saved state inside its time limit.
pub(super) const SAVED_STATE_PREPARATION_MESSAGE: &str = "cargo-berth prepares its saved state after an update. This edit was not made. Try the edit again.";

// unfinished check of a Bash call
/// The Bash hook appended a record, and then did not get a lock or the earlier claims that it
/// needs.
pub(super) const UNFINISHED_CHECK_DETAIL: &str = "The check could not get some of its data. The next Bash call checks the changed files again. Run `cargo-berth board --json` to read the current reservations.";
pub(super) const UNFINISHED_CHECK_SUMMARY: &str =
    "cargo-berth changed the ledger, but it did not finish the check of this Bash call.";
/// The Bash hook did not get a lock that it needs, and the last store of the saved state failed.
pub(super) const UNSAVED_STATE_DETAIL: &str = "The last write of the file replay-checkpoint.json in the cargo-berth folder of the common Git directory failed. Until a write succeeds, each cargo-berth process can read the complete journal. Examine the free disk space and the permissions of that folder. The next Bash call checks the changed files again.";
pub(super) const UNSAVED_STATE_SUMMARY: &str =
    "cargo-berth did not check this Bash call. Its last store of the saved state failed.";

// worktree administration
/// The common Git directory that has one entry for each linked worktree.
pub(super) const WORKTREES_DIRECTORY: &str = "worktrees";
/// The file in each entry of the common `worktrees` directory that names the worktree folder.
pub(super) const WORKTREE_FOLDER_FILE: &str = "gitdir";
