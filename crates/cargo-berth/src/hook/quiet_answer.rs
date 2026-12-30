//! The remembered quiet answer of one hook reader.
//!
//! A `PostToolUse` check loads the live reservation state and the history of its worktree, and more
//! when an answer needs it. In a large repository that costs time and memory after each Bash call,
//! although most calls change nothing. After a completed check that tells the reader nothing new,
//! this module writes a note with a digest of the state of this worktree and the foreign-held
//! files and their holder report. When the next call of the same reader finds the same digest, the
//! hook gives the quiet answer with both members again and loads nothing. A
//! `session_worktree_mismatch` that is repeated, or that has no work to protect, is the one failed
//! check that writes a note, because the complete check fails in the same way.
//!
//! An answer that only repeats what the reader was told also writes a note, also when an incursion
//! is still open. A new claim, a resolved incursion and a new incident each add a journal record,
//! and the digest contains the length of the journal, so each of them ends the note.
//!
//! The note can only shorten a check. A part that cannot be read, an unreadable note, a note
//! without a holder report and a note older than [`NOTE_LIFETIME`] all lead to the complete check.
//! The age limit covers what the digest does not contain: the time, and the files and `HEAD` of
//! other worktrees. A complete check could report a write there at once. The list of the
//! foreign-held files also depends on the files in the worktree of the holder. With a note, this
//! reader can learn of a change there up to [`NOTE_LIFETIME`] later, and then the time of the next
//! check is added.

use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::Deserialize;
use serde::Serialize;

use super::bash_observation;
use super::constants::NOTE_LIFETIME;
use super::state_digest::StateDigest;
use super::told_record::HookReader;
use crate::drift::CheckedBashFiles;
use crate::gate_timing::GateStep;
use crate::ledger::WorktreeContext;
use crate::ledger::publication;
use crate::session;
use crate::slow_call;

/// The state one Bash call is checked against, read before the check starts.
pub(super) struct ObservedState<'reader> {
    reader:           &'reader HookReader,
    worktree_context: WorktreeContext,
    digest:           StateDigest,
}

/// The file form of one remembered quiet answer.
#[derive(Debug, Deserialize, Serialize)]
struct QuietNote {
    digest:             StateDigest,
    written_at:         SystemTime,
    #[serde(flatten)]
    checked_bash_files: CheckedBashFiles,
}

impl<'reader> ObservedState<'reader> {
    /// Read the state of the worktree this process has entered.
    ///
    /// `None` means that some part has no certain value, so no note applies and none is written.
    pub(super) fn read(reader: &'reader HookReader) -> Option<Self> {
        let _step = GateStep::BashStateRead.enter();
        let directory = session::command_directory().ok()?;
        let worktree_context = WorktreeContext::discover(&directory).ok()?;
        bash_observation::remove_old_baseline(&worktree_context);
        slow_call::remember_directory(&worktree_context.ledger_directory());
        let program = std::env::current_exe().ok()?;
        let digest = StateDigest::read(&program, reader, &worktree_context)?;
        Some(Self {
            reader,
            worktree_context,
            digest,
        })
    }

    /// The foreign-held files and the holder report that this reader got for exactly this state
    /// within [`NOTE_LIFETIME`].
    pub(super) fn quiet_answer(&self) -> Option<CheckedBashFiles> {
        fs::read(self.note_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<QuietNote>(&bytes).ok())
            .filter(|quiet_note| {
                quiet_note.checked_bash_files.can_reuse()
                    && quiet_note.digest == self.digest
                    && quiet_note.is_current(SystemTime::now())
            })
            .map(|quiet_note| quiet_note.checked_bash_files)
    }

    /// Remember the foreign-held files and the holder report for the state from before the check.
    ///
    /// A change during the check is not certain to be in the answer. A change that the digest
    /// covers gives the next call another digest, so this note does not apply to that call. The
    /// module text names what the digest leaves out. The caller skips this note when a retry
    /// needs the prior baseline.
    pub(super) fn remember_quiet_answer(&self, checked_bash_files: &CheckedBashFiles) {
        if !checked_bash_files.can_reuse() {
            return;
        }
        publication::publish_record(
            &self.note_path(),
            &QuietNote {
                digest:             self.digest,
                written_at:         SystemTime::now(),
                checked_bash_files: checked_bash_files.clone(),
            },
        );
    }

    /// Whether the check left a baseline for the next Bash call.
    pub(super) fn has_baseline(&self) -> bool {
        bash_observation::has_baseline(&self.worktree_context)
    }

    fn note_path(&self) -> PathBuf {
        self.reader
            .quiet_note_path(&self.worktree_context.ledger_directory())
    }
}

impl QuietNote {
    /// Whether `now` is within [`NOTE_LIFETIME`] after the check.
    fn is_current(&self, now: SystemTime) -> bool {
        now.duration_since(self.written_at)
            .is_ok_and(|age| age <= NOTE_LIFETIME)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use std::time::SystemTime;

    use super::CheckedBashFiles;
    use super::NOTE_LIFETIME;
    use super::QuietNote;
    use super::StateDigest;

    #[test]
    fn a_quiet_note_is_current_until_the_end_of_its_lifetime() {
        let written_at = SystemTime::UNIX_EPOCH + NOTE_LIFETIME;
        let quiet_note = QuietNote {
            digest: StateDigest::default(),
            written_at,
            checked_bash_files: CheckedBashFiles::default(),
        };

        assert!(quiet_note.is_current(written_at));
        assert!(quiet_note.is_current(written_at + NOTE_LIFETIME));
        assert!(!quiet_note.is_current(written_at + NOTE_LIFETIME + Duration::from_nanos(1)));
        assert!(!quiet_note.is_current(written_at - Duration::from_nanos(1)));

        // The literal value fixes the documented limit of 5 minutes on purpose.
        let documented_end = written_at + Duration::from_mins(5);
        assert!(quiet_note.is_current(documented_end));
        assert!(!quiet_note.is_current(documented_end + Duration::from_nanos(1)));
    }
}
