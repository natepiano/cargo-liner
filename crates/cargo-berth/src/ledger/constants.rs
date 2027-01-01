//! Constants for the shared reservation ledger.

use std::time::Duration;

// file names
pub(super) const COORDINATION_RUN_MARKER_ENTRY_PREFIX: &str = "run-";
pub(super) const COORDINATION_RUN_MARKER_FILE_NAME: &str = "cargo-berth-run-id";
pub(super) const COORDINATION_RUN_MARKER_RETIREMENT_SUFFIX: &str = "retiring";
/// An empty file that exists after `git::keep_commits_of_earlier_ends` was complete.
pub(super) const EARLIER_ENDS_CHECK_FILE_NAME: &str = "earlier-ends-checked";
pub(crate) const GATE_TARGETS_FILE_NAME: &str = "gate-targets";
pub(super) const GATE_TARGETS_TEMPORARY_FILE_NAME: &str = "gate-targets.tmp";
pub(super) const HISTORY_COMPACTION_CHECK_FILE_NAME: &str = "history-compaction-checked";
pub(super) const JOURNAL_COMPACTION_REFUSAL_FILE_NAME: &str = "journal-compaction-refused.json";
pub(super) const JOURNAL_COMPACTION_TEMPORARY_FILE_NAME: &str = "journal.ndjson.compact.tmp";
pub(crate) const JOURNAL_FILE_NAME: &str = "journal.ndjson";
/// The counts of the last compaction plan for each operation, which a person can read.
pub(super) const JOURNAL_OPERATIONS_FILE_NAME: &str = "journal-operations.json";
pub(super) const JOURNAL_REINITIALIZATION_TEMPORARY_FILE_NAME: &str = "journal.reinitialize.tmp";
pub(crate) const LEGACY_BASELINE: &str = "cargo-berth-bash.json";
pub(super) const LOCK_FILE_NAME: &str = "mutation.lock";
pub(super) const PROJECTION_FILE_NAME: &str = "reservations.json";
pub(super) const PROJECTION_TEMPORARY_FILE_NAME: &str = "reservations.json.tmp";
pub(super) const REPLAY_CHECKPOINT_FILE_NAME: &str = "replay-checkpoint.json";
/// An empty file that exists while the last store of the replay checkpoint is a failed one.
pub(super) const REPLAY_CHECKPOINT_STORE_FAILURE_FILE_NAME: &str = "replay-checkpoint-store-failed";
pub(super) const REPO_INSTANCE_ID_FILE_NAME: &str = "repo-instance-id";
pub(crate) const WORKTREE_ID_FILE_NAME: &str = "cargo-berth-worktree-id";

// file operations
pub(super) const ACQUIRE_LEDGER_MUTATION_LOCK: &str = "acquire the ledger mutation lock";
pub(super) const CREATE_JOURNAL: &str = "create the journal";
pub(super) const CREATE_REPLACEMENT_JOURNAL: &str = "create the replacement journal";
pub(super) const CREATE_TEMPORARY_PROJECTION: &str = "create the temporary projection";
pub(super) const INSPECT_JOURNAL: &str = "inspect the journal";
pub(super) const LOCK_JOURNAL_FOR_REBUILD: &str =
    "lock the journal to rebuild the replay checkpoint";
pub(super) const OPEN_JOURNAL: &str = "open the journal";
/// The step in which a compaction opens the original journal.
pub(super) const OPEN_JOURNAL_FOR_COMPACTION: &str = "open the journal for compaction";
pub(super) const OPEN_LEDGER_MUTATION_LOCK: &str = "open the ledger mutation lock";
pub(super) const OPEN_LOCK_ACQUISITION_LOG: &str = "open the lock acquisition log";
pub(super) const OPEN_LOCK_WAIT_LOG: &str = "open the lock wait log";
pub(super) const READ_JOURNAL: &str = "read the journal";
/// The step in which a compaction reads the original journal to copy it or to inspect its end.
pub(super) const READ_JOURNAL_FOR_COMPACTION: &str = "read the journal for compaction";
pub(super) const READ_PROJECTION: &str = "read the projection";
pub(super) const REPLACE_JOURNAL: &str = "replace the journal";
pub(super) const REPLACE_PROJECTION: &str = "replace the projection";
pub(super) const SEEK_JOURNAL: &str = "seek in the journal";
pub(super) const START_WAITER_LEDGER_MUTATION_LOCK: &str =
    "start the waiter for the ledger mutation lock";
pub(super) const SYNC_JOURNAL: &str = "sync the journal";
pub(super) const SYNC_REPLACEMENT_JOURNAL: &str = "sync the replacement journal";
pub(super) const TRUNCATE_JOURNAL: &str = "truncate the journal";
/// The step in which a compaction writes the kept records to its temporary journal.
pub(super) const WRITE_COMPACTED_JOURNAL: &str = "write the compacted journal";
pub(super) const WRITE_LOCK_ACQUISITION_LOG: &str = "write the lock acquisition log";
pub(super) const WRITE_LOCK_WAIT_LOG: &str = "write the lock wait log";
pub(super) const WRITE_TEMPORARY_PROJECTION: &str = "write the temporary projection";

// git reference validation
pub(super) const DELETE_CONTROL_BYTE: u8 = 0x7f;

// journal compaction
/// The version of the compaction plan. Increase it when a plan writes new facts or removes other
/// records, so that the saved result of an older plan does not hold back the first new plan.
pub(super) const COMPACTION_PLAN_VERSION: u32 = 1;
/// How long an automatic compaction with a verified rewrite waits for the mutation lock. The wait
/// is short because a command waits for the compaction.
pub(super) const COMPACTION_PUBLICATION_LOCK_WAIT: Duration = Duration::from_millis(250);
/// How long automatic compaction of a journal file waits after the start of an attempt that was
/// killed or could not publish its rewrite. Each try can make a complete rewrite while a command
/// waits, so this permits about six tries in one hour. The removable bytes only stay on the disk
/// for longer.
pub(super) const COMPACTION_PUBLICATION_RETRY_INTERVAL: Duration = Duration::from_mins(10);
/// Start at most one maintenance check per interval. A check removes abandoned temporary files and
/// counts expired history toward a due compaction.
pub(super) const HISTORY_COMPACTION_CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Allow time for writers to create and lock their temporary files.
pub(super) const JOURNAL_COMPACTION_TEMPORARY_GRACE: Duration = Duration::from_hours(24);
/// Start automatic compaction when superseded records and expired history hold this many bytes
/// together. A plan that frees fewer bytes writes no journal, and the next plan waits until the
/// removable bytes grow by this many. After a refusal, retry when the journal grows by this many
/// bytes.
pub(super) const JOURNAL_COMPACTION_THRESHOLD_BYTES: u64 = 16 * 1_024 * 1_024;
/// How many roots `journal-operations.json` names, the root that keeps the most bytes first.
pub(super) const LARGEST_HISTORY_ROOTS: usize = 10;

// journal limits
/// Maximum encoded caller-input bytes, excluding the evidence accompanying a declaration.
///
/// Exceeding this is reported as [`CorrectableTransactionInput`], so the limit may only bind
/// content the caller supplied: scopes, provenance, purpose and new explanations. The complete
/// record, including its engine-derived evidence and envelope, belongs under
/// [`MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES`] instead.
///
/// [`CorrectableTransactionInput`]: super::error::CorrectableTransactionInput
pub(super) const MAXIMUM_JOURNAL_RECORD_BYTES: usize = 16 * 1_024;
/// Maximum complete journal record bytes, including engine-derived evidence.
///
/// A branch's unmerged surface and the paths drift observed both grow with the repository, not
/// with anything a caller declared, so no reader can shorten them. Holding such a record to the
/// caller's limit lets one branch's size stop every ref update in the repository, which is what
/// this separate ceiling exists to prevent. It is set far above any surface a working repository
/// produces — roughly fifty thousand paths — so that breaching it still means a runaway rather
/// than an ordinary large branch.
pub(super) const MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES: usize = 4 * 1_024 * 1_024;
/// Maximum JSON-encoded string-content bytes retained for one actor identity input.
pub(super) const MAXIMUM_RECORDED_IDENTITY_INPUT_VALUE_BYTES: usize = 256;

// journal record text
/// The text that each claim record holds. A search for it finds the claims before a decode.
pub(super) const CLAIM_OPERATION: &str = r#""op":"claim""#;

// ledger layout
pub(super) const LEDGER_DIRECTORY_NAME: &str = "cargo-berth";

// lock-free reads
/// Reads before a projection that is ahead of the journal is an error.
pub(super) const PROJECTION_READ_ATTEMPTS: u32 = 3;
/// Reads before a replaced journal is an error. Each new read needs one more complete compaction
/// during the read before it, so only a file system that reports unstable file identities gets to
/// this limit.
pub(super) const REPLACED_JOURNAL_READ_ATTEMPTS: u32 = 32;

// mutation preparation
/// Optimistic attempts before preparation holds the mutation lock to prevent invalidation.
pub(super) const MUTATION_PREPARATION_ATTEMPTS: u32 = 8;
/// Exponential jitter window base in milliseconds, before unlocked re-preparation.
pub(super) const MUTATION_RETRY_WINDOW_BASE_MILLISECONDS: u64 = 2;

// lock acquisition
pub(crate) const MUTATING_VERB_CONTENTION_TOLERANCE: Duration = Duration::from_secs(60);
/// Test-only path. Each queued wait appends its timeout.
/// Each lock attempt appends one line to the sibling file with the `.acquisitions` extension.
pub(super) const MUTATION_LOCK_READY_PATH_ENVIRONMENT: &str =
    "CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH";
/// How long after its start a hook can wait while another process replays the journal from its
/// start. The edit hook then refuses the edit. The Bash hook waits only after its first record.
///
/// Codex ends an edit hook after 30 s, and its Bash hook ends this program after 25 s. Claude Code
/// ends a hook after 600 s. When an edit hook reaches the limit of its harness, the harness makes
/// the edit, so the hook must answer before that limit.
pub(super) const SAVED_STATE_HOOK_WAIT: Duration = Duration::from_secs(20);

// process context
/// Claude Code sets this to its own session id in every command a session runs.
pub(crate) const CLAUDE_CODE_SESSION_ENVIRONMENT: &str = "CLAUDE_CODE_SESSION_ID";
pub(super) const COORDINATION_RUN_ENVIRONMENT: &str = "CARGO_BERTH_RUN";
pub(super) const GIT_COMMON_DIRECTORY_ENVIRONMENT: &str = "GIT_COMMON_DIR";
pub(super) const GIT_DIRECTORY_ENVIRONMENT: &str = "GIT_DIR";
pub(crate) const HARNESS_SESSION_ENVIRONMENT: &str = "CARGO_BERTH_SESSION_ID";

// parallel journal replay
pub(super) const DECODE_BATCH_BYTES: usize = 256 * 1_024;
pub(super) const DECODE_WORKERS: usize = 8;
pub(super) const PARALLEL_REPLAY_BYTES: usize = 16 * 1_024 * 1_024;
pub(super) const QUEUED_BATCHES_PER_WORKER: usize = 3;

// replay checkpoint
pub(super) const CHECKPOINT_PART_COUNT: usize = 7;
/// The history part is the last one.
pub(super) const HISTORY_PART: usize = CHECKPOINT_PART_COUNT - 1;
/// Allow a refresh after this many journal bytes when the write budget covers it.
pub(super) const REPLAY_CHECKPOINT_INTERVAL_BYTES: u64 = 256 * 1_024;
/// Allow a refresh after this many journal records when the write budget covers it.
pub(super) const REPLAY_CHECKPOINT_INTERVAL_RECORDS: u64 = 256;
/// Maximum checkpoint bytes per journal byte appended since the last refresh.
/// In a 79-call Mac release cycle at ratio 8, the smaller fold reduced mean hook CPU
/// from 276 ms to 199 ms and checkpoint bytes written from 43.4 MB to 28.7 MB.
pub(super) const REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO: u64 = 8;

// session journal reads
/// The size of the first read that finds the record before a saved session position. Most records
/// fit in it. Each later read is two times as large.
pub(super) const FIRST_SESSION_RECORD_READ_BYTES: u64 = 4_096;

// test deadlines
/// Test-only milliseconds that replace the total gate deadline in debug builds. The shorter
/// deadline counts from the gate worker's first mutation lock wait, not from the gate's start.
pub(crate) const GATE_DEADLINE_ENVIRONMENT: &str = "CARGO_BERTH_TEST_GATE_DEADLINE_MS";
/// Test-only milliseconds that can shorten mutation lock contention in debug builds.
pub(super) const MUTATION_LOCK_CONTENTION_TOLERANCE_ENVIRONMENT: &str =
    "CARGO_BERTH_TEST_LOCK_CONTENTION_TOLERANCE_MS";
/// Test-only milliseconds that can shorten [`SAVED_STATE_HOOK_WAIT`] in debug builds.
pub(super) const SAVED_STATE_HOOK_WAIT_ENVIRONMENT: &str =
    "CARGO_BERTH_TEST_SAVED_STATE_HOOK_WAIT_MS";

// wire format
/// The schema version written by new projection caches.
pub(super) const CURRENT_PROJECTION_SCHEMA_VERSION: u32 = 3;
/// The schema version written by new append-only journal records.
pub(super) const CURRENT_SCHEMA_VERSION: u32 = 2;
/// The format of the replay checkpoint, which stores a [`JournalReplay`] serialized.
///
/// Bump on any change to the serialized form of [`JournalReplay`] or of any type it holds, so a
/// checkpoint written by another build is ignored instead of decoded.
///
/// [`JournalReplay`]: super::journal::JournalReplay
pub(super) const FOLD_FORMAT_VERSION: u32 = 16;

/// Shorten a supplied duration using unsigned milliseconds from a debug-only test hook.
pub(crate) fn shortened_by_environment(variable: &str, supplied: Duration) -> Duration {
    #[cfg(debug_assertions)]
    {
        std::env::var(variable)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map_or(supplied, |milliseconds| {
                supplied.min(Duration::from_millis(milliseconds))
            })
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = variable;
        supplied
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::process::Command;
    use std::time::Duration;

    use super::MUTATING_VERB_CONTENTION_TOLERANCE;
    use super::MUTATION_LOCK_CONTENTION_TOLERANCE_ENVIRONMENT;
    use super::shortened_by_environment;
    use crate::git::CommandDeadlineExt as _;

    const EXPECTED_MILLISECONDS: &str = "CARGO_BERTH_TEST_EXPECTED_DEADLINE_MS";
    const SHORTENED: Duration = Duration::from_millis(25);

    #[cfg(debug_assertions)]
    #[test]
    fn shortened_by_environment_only_shortens() -> Result<(), Box<dyn std::error::Error>> {
        assert_shortened_by_environment_cases(
            "ledger::constants::tests::shortened_by_environment_only_shortens",
        )
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn shortened_by_environment_ignores_override_in_release()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_shortened_by_environment_cases(
            "ledger::constants::tests::shortened_by_environment_ignores_override_in_release",
        )
    }

    fn assert_shortened_by_environment_cases(
        test_name: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Re-execute this unit test so environment cases cannot race other tests.
        let supplied = MUTATING_VERB_CONTENTION_TOLERANCE;
        if let Ok(expected) = env::var(EXPECTED_MILLISECONDS) {
            assert_eq!(
                shortened_by_environment(MUTATION_LOCK_CONTENTION_TOLERANCE_ENVIRONMENT, supplied),
                Duration::from_millis(expected.parse()?)
            );
            assert_eq!(
                shortened_by_environment(
                    MUTATION_LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
                    Duration::ZERO,
                ),
                Duration::ZERO,
            );
            return Ok(());
        }
        for (value, expected) in [
            (None, supplied),
            (Some("invalid".to_owned()), supplied),
            (Some("-1".to_owned()), supplied),
            (Some("18446744073709551616".to_owned()), supplied),
            (Some((supplied.as_millis() + 1).to_string()), supplied),
            (Some(SHORTENED.as_millis().to_string()), SHORTENED),
            (Some("0".to_owned()), Duration::ZERO),
        ] {
            let mut command = Command::new(env::current_exe()?);
            command.args(["--exact", test_name, "--nocapture"]);
            command.env_remove(MUTATION_LOCK_CONTENTION_TOLERANCE_ENVIRONMENT);
            if let Some(value) = value {
                command.env(MUTATION_LOCK_CONTENTION_TOLERANCE_ENVIRONMENT, value);
            }
            let expected = if cfg!(debug_assertions) {
                expected
            } else {
                supplied
            };
            let output = command
                .env(EXPECTED_MILLISECONDS, expected.as_millis().to_string())
                .bounded_output()?;
            assert!(output.status.success(), "{output:?}");
        }
        Ok(())
    }
}
