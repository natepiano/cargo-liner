//! The remembered quiet answer of one hook reader.
//!
//! A `PostToolUse` check loads the live reservation state and the history of its worktree, and more
//! when an answer needs it. In a large repository that costs time and memory after each Bash call,
//! although most calls change nothing. After a completed check that tells the reader nothing new,
//! this module writes a note with a digest of the state of this worktree and the list of the
//! foreign-held files. When the next call of the same reader finds the same digest, the hook gives
//! the quiet answer with that list again and loads nothing. A `session_worktree_mismatch` that is
//! repeated, or that has no work to protect, is the one failed check that writes a note, because
//! the complete check fails in the same way.
//!
//! An answer that only repeats what the reader was told also writes a note, also when an incursion
//! is still open. A new claim, a resolved incursion and a new incident each add a journal record,
//! and the digest contains the length of the journal, so each of them ends the note.
//!
//! The note can only shorten a check. A part that cannot be read, a note that cannot be read
//! and a note older than [`NOTE_LIFETIME`] all lead to the complete check. The age limit covers
//! what the digest does not contain: the time, and the files and `HEAD` of other worktrees. A
//! complete check could report a write there at once. The list of the foreign-held files also
//! depends on the files in the worktree of the holder. With a note, this reader can learn of a
//! change there up to [`NOTE_LIFETIME`] later, and then the time of the next check is added.

use std::fs;
use std::fs::Metadata;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;

use serde::Deserialize;
use serde::Serialize;
use sha2::Digest as _;
use sha2::Sha256;

use super::bash_observation;
use super::constants::WORKTREE_FOLDER_FILE;
use super::told_record::HookReader;
use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::drift;
use crate::git::RepositorySnapshot;
use crate::git::WorktreeOperation;
use crate::git::WorktreeSettlement;
use crate::ids::ReservationScopePath;
use crate::ledger;
use crate::ledger::WorktreeContext;
use crate::ledger::publication;
use crate::scope::PathCase;
use crate::session;

/// The longest time one quiet answer stands without a complete check.
const NOTE_LIFETIME: Duration = Duration::from_mins(5);
/// The directories under the common Git directory that hold branches and remote branches.
const BRANCH_DIRECTORIES: [&str; 2] = ["refs/heads", "refs/remotes"];
/// The other common Git files that hold references, in both reference formats.
const REFERENCE_FILES: [&str; 2] = ["packed-refs", REFERENCE_TABLE_LIST];
/// The list of the reference tables of one Git directory, in the reftable format.
const REFERENCE_TABLE_LIST: &str = "reftable/tables.list";
/// The common Git directory that has one entry for each linked worktree.
const WORKTREES_DIRECTORY: &str = "worktrees";

/// The state one Bash call is checked against, read before the check starts.
pub(super) struct ObservedState<'reader> {
    reader:           &'reader HookReader,
    worktree_context: WorktreeContext,
    digest:           StateDigest,
}

/// A digest of the inputs of a quiet answer in this worktree and its repository.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct StateDigest([u8; 32]);

/// The file form of one remembered quiet answer.
#[derive(Debug, Deserialize, Serialize)]
struct QuietNote {
    state:              StateDigest,
    written_at:         SystemTime,
    /// The dirty files that other units protected at the time of the check.
    foreign_held_files: Vec<ReservationScopePath>,
}

impl<'reader> ObservedState<'reader> {
    /// Read the state of the worktree this process has entered.
    ///
    /// `None` means that some part has no certain value, so no note applies and none is written.
    pub(super) fn read(reader: &'reader HookReader) -> Option<Self> {
        let directory = session::command_directory().ok()?;
        let worktree_context = WorktreeContext::discover(&directory).ok()?;
        let program = std::env::current_exe().ok()?;
        let digest = StateDigest::read(&program, reader, &worktree_context)?;
        Some(Self {
            reader,
            worktree_context,
            digest,
        })
    }

    /// The foreign-held files of the quiet answer that this reader got for exactly this state
    /// within [`NOTE_LIFETIME`].
    pub(super) fn quiet_answer(&self) -> Option<Vec<ReservationScopePath>> {
        fs::read(self.note_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<QuietNote>(&bytes).ok())
            .filter(|quiet_note| {
                quiet_note.state == self.digest
                    && SystemTime::now()
                        .duration_since(quiet_note.written_at)
                        .is_ok_and(|age| age <= NOTE_LIFETIME)
            })
            .map(|quiet_note| quiet_note.foreign_held_files)
    }

    /// Remember a quiet answer and its foreign-held files for the state from before the check.
    ///
    /// A change during the check is not certain to be in the answer. A change that the digest
    /// covers gives the next call another digest, so this note does not apply to that call. The
    /// module text names what the digest leaves out. A check that discarded its baseline compared
    /// no files, so it writes no note, unless it failed with a repeated mismatch.
    pub(super) fn remember_quiet_answer(&self, foreign_held_files: &[ReservationScopePath]) {
        publication::publish_record(
            &self.note_path(),
            &QuietNote {
                state:              self.digest,
                written_at:         SystemTime::now(),
                foreign_held_files: foreign_held_files.to_vec(),
            },
        );
    }

    /// Whether the check left a baseline for the next Bash call.
    pub(super) fn has_baseline(&self) -> bool {
        bash_observation::has_baseline(self.worktree_context.administrative_directory())
    }

    fn note_path(&self) -> PathBuf {
        self.reader
            .quiet_note_path(&self.worktree_context.ledger_directory())
    }
}

impl StateDigest {
    fn read(
        program: &Path,
        reader: &HookReader,
        worktree_context: &WorktreeContext,
    ) -> Option<Self> {
        let administrative_directory = worktree_context.administrative_directory();
        if matches!(
            WorktreeSettlement::observe(administrative_directory),
            WorktreeSettlement::GitOperationInProgress
        ) {
            return None;
        }
        let mut state = StateHasher(Sha256::new());
        state.program(program)?;
        state.part(&reader.identity());
        state.caller(reader, worktree_context)?;
        state.journal(&worktree_context.journal_path())?;
        state.worktree_head(administrative_directory)?;
        state
            .part(format!("{:?}", WorktreeOperation::observe(administrative_directory)).as_bytes());
        state.references(worktree_context.common_git_directory())?;
        state.changed_files(worktree_context)?;
        Some(Self(state.0.finalize().into()))
    }
}

/// Collects the parts of one [`StateDigest`].
struct StateHasher(Sha256);

impl StateHasher {
    /// The length keeps two adjacent parts from reading as one other pair.
    fn part(&mut self, bytes: &[u8]) {
        self.0.update(bytes.len().to_le_bytes());
        self.0.update(bytes);
    }

    /// A new program can answer the same state in another way.
    fn program(&mut self, program: &Path) -> Option<()> {
        self.identity(&fs::metadata(program).ok()?);
        Some(())
    }

    /// The policy, the coordination identity, the claims of each session and the lines this reader
    /// was already told.
    fn caller(&mut self, reader: &HookReader, worktree_context: &WorktreeContext) -> Option<()> {
        let Ok(Enrollment::Enrolled(berth_config)) =
            BerthConfig::read(&worktree_context.configuration_lookup())
        else {
            return None;
        };
        self.part(format!("{berth_config:?}").as_bytes());
        let resolved = ledger::resolve_identity(worktree_context).ok()?;
        self.part(resolved.worktree_id.to_string().as_bytes());
        self.part(format!("{:?}", resolved.edit_authorization()).as_bytes());
        let path_case = PathCase::read(worktree_context.common_git_directory()).ok()?;
        self.part(format!("{path_case:?}").as_bytes());
        let ledger_directory = worktree_context.ledger_directory();
        // An edit hook publishes the same content again, so the file identity is not a change.
        self.content(&session::identity_mapping_path(&ledger_directory))?;
        self.path(&reader.told_record_path(&ledger_directory))?;
        // A refused claim removes the drift fingerprint, so that the next call checks again.
        let fingerprint = drift::fingerprint_cache_path(
            worktree_context.common_git_directory(),
            resolved.worktree_id,
        );
        self.part(&[u8::from(fingerprint.try_exists().ok()?)]);
        Some(())
    }

    /// The journal only grows, or a rewrite replaces it with a new file.
    fn journal(&mut self, journal_path: &Path) -> Option<()> {
        let journal = fs::metadata(journal_path).ok()?;
        for value in [journal.dev(), journal.ino(), journal.len()] {
            self.0.update(value.to_le_bytes());
        }
        Some(())
    }

    /// The files that Git replaces at each switch, so a switch and its return also change the
    /// digest.
    ///
    /// With the reftable format, `HEAD` stays the same, and a switch replaces the table list.
    fn worktree_head(&mut self, administrative_directory: &Path) -> Option<()> {
        self.path(&administrative_directory.join("HEAD"))?;
        self.path(&administrative_directory.join(REFERENCE_TABLE_LIST))
    }

    /// Every branch and remote branch, and whether Git added, removed or moved a linked worktree.
    fn references(&mut self, common_git_directory: &Path) -> Option<()> {
        for file in REFERENCE_FILES {
            self.path(&common_git_directory.join(file))?;
        }
        let worktrees = common_git_directory.join(WORKTREES_DIRECTORY);
        self.path(&worktrees)?;
        for worktree in sorted_entries(&worktrees)? {
            self.path(&worktree.join(WORKTREE_FOLDER_FILE))?;
        }
        for directory in BRANCH_DIRECTORIES {
            self.directory(&common_git_directory.join(directory))?;
        }
        Some(())
    }

    fn directory(&mut self, directory: &Path) -> Option<()> {
        for path in sorted_entries(directory)? {
            if fs::symlink_metadata(&path).ok()?.is_dir() {
                self.directory(&path)?;
            } else {
                self.part(path.as_os_str().as_bytes());
                self.path(&path)?;
            }
        }
        Some(())
    }

    /// Git's status, and the identity of each file it names.
    ///
    /// The status alone stays the same when a file that is already dirty changes again.
    fn changed_files(&mut self, worktree_context: &WorktreeContext) -> Option<()> {
        let repository = RepositorySnapshot::new(worktree_context.clone());
        let status = repository.working_tree_status().ok()?;
        self.part(&status.porcelain);
        for path in drift::working_tree_changed_paths(status).ok()? {
            let file = worktree_context.repository_root().join(path.as_str());
            // A directory here is another repository, and its own time does not show its changes.
            if fs::symlink_metadata(&file).is_ok_and(|metadata| metadata.is_dir()) {
                return None;
            }
            self.path(&file)?;
        }
        Some(())
    }

    /// The bytes of one file, for a file that a writer can replace without a change.
    fn content(&mut self, path: &Path) -> Option<()> {
        match fs::read(path) {
            Ok(bytes) => {
                self.0.update([1]);
                self.part(&bytes);
                Some(())
            },
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.0.update([0]);
                Some(())
            },
            Err(_) => None,
        }
    }

    /// The identity of one path, or the fact that nothing has this name.
    fn path(&mut self, path: &Path) -> Option<()> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                self.0.update([1]);
                self.identity(&metadata);
                Some(())
            },
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.0.update([0]);
                Some(())
            },
            Err(_) => None,
        }
    }

    /// The status change time moves on each write, also when a tool restores the modified time.
    fn identity(&mut self, metadata: &Metadata) {
        self.0.update(metadata.mode().to_le_bytes());
        for value in [metadata.dev(), metadata.ino(), metadata.len()] {
            self.0.update(value.to_le_bytes());
        }
        for value in [
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ] {
            self.0.update(value.to_le_bytes());
        }
    }
}

/// The entries of `directory` in one stable order. A missing directory has none.
fn sorted_entries(directory: &Path) -> Option<Vec<PathBuf>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut paths = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    paths.sort();
    Some(paths)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::time::Duration;
    use std::time::SystemTime;

    use cargo_berth_test_support::CommandDeadlineExt as _;
    use sha2::Digest as _;
    use sha2::Sha256;

    use super::StateDigest;
    use super::StateHasher;
    use crate::hook::told_record::HookReader;
    use crate::ledger::Ledger;
    use crate::ledger::WorktreeContext;
    use crate::session::HarnessSessionId;

    fn digest(parts: &[&[u8]]) -> StateDigest {
        let mut state = StateHasher(Sha256::new());
        for part in parts {
            state.part(part);
        }
        StateDigest(state.0.finalize().into())
    }

    #[test]
    fn adjacent_parts_do_not_merge() {
        assert_ne!(digest(&[b"ab", b"c"]), digest(&[b"a", b"bc"]));
    }

    #[test]
    fn the_state_of_a_worktree_includes_the_program() {
        let repository = tempfile::tempdir().expect("a scratch repository");
        let git_init = cargo_berth_test_support::fixture_git_command()
            .args(["init", "--quiet"])
            .current_dir(repository.path())
            .bounded_status()
            .expect("git should initialize a scratch repository");
        assert!(git_init.success());
        Ledger::initialize(repository.path()).expect("initialize the ledger");
        let worktree_context =
            WorktreeContext::discover(repository.path()).expect("discover the worktree");
        let reader = HookReader::for_payload(
            "quiet-answer-session"
                .parse::<HarnessSessionId>()
                .expect("the session id should be valid"),
            None,
        );
        let programs = tempfile::tempdir().expect("a scratch directory");
        let state_with = |name: &str| {
            let program = programs.path().join(name);
            std::fs::write(&program, "program").expect("write the program");
            StateDigest::read(&program, &reader, &worktree_context).expect("read the state")
        };
        let installed = state_with("installed");

        assert_eq!(
            installed,
            StateDigest::read(
                &programs.path().join("installed"),
                &reader,
                &worktree_context
            )
            .expect("read the state again")
        );
        assert_ne!(installed, state_with("replacement"));
    }

    #[test]
    fn a_switch_with_the_reftable_format_changes_the_state() {
        let worktree = tempfile::tempdir().expect("a scratch directory");
        let table_list = worktree.path().join(super::REFERENCE_TABLE_LIST);
        std::fs::create_dir_all(table_list.parent().expect("the table directory"))
            .expect("make the table directory");
        std::fs::write(worktree.path().join("HEAD"), "ref: refs/heads/.invalid\n")
            .expect("write the constant head");
        let list = |content: &str| {
            std::fs::write(&table_list, content).expect("write the table list");
            let mut state = StateHasher(Sha256::new());
            state
                .worktree_head(worktree.path())
                .expect("read the head of the worktree");
            StateDigest(state.0.finalize().into())
        };

        assert_ne!(list("first"), list("second"));
    }

    #[test]
    fn a_restored_modified_time_still_changes_the_file_identity() {
        let directory = tempfile::tempdir().expect("a scratch directory");
        let path = directory.path().join("dirty.rs");
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let write = |content: &str| {
            std::fs::write(&path, content).expect("write the dirty file");
            std::fs::File::options()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_modified(modified))
                .expect("set the modified time");
            let mut state = StateHasher(Sha256::new());
            state.path(&path).expect("read the file identity");
            StateDigest(state.0.finalize().into())
        };
        let before = write("first");
        std::thread::sleep(Duration::from_millis(20));

        assert_ne!(before, write("other"));
    }
}
