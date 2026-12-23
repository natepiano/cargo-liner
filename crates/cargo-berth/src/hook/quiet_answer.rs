//! The remembered quiet answer of one hook reader.
//!
//! A `PostToolUse` check loads the complete saved reservation state. In a large repository that
//! costs seconds and hundreds of megabytes after each Bash call, although most calls change
//! nothing. After a completed check with nothing to say, this module writes a note with a digest
//! of the state of this worktree. When the next call of the same reader finds the same digest, the
//! hook gives the quiet answer again and loads nothing. A repeated `session_worktree_mismatch` is
//! the one failed check that writes a note, because the complete check fails in the same way.
//!
//! The note can only shorten a check. A part that cannot be read, a note that cannot be read
//! and a note older than [`NOTE_LIFETIME`] all lead to the complete check. The age limit covers
//! what the digest does not contain: the time, and the files and `HEAD` of other worktrees. A
//! complete check could report a write there at once. With a note, this reader can learn of it up
//! to [`NOTE_LIFETIME`] later.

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

use super::told_record;
use super::told_record::HookReader;
use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::drift;
use crate::git::RepositorySnapshot;
use crate::git::WorktreeOperation;
use crate::git::WorktreeSettlement;
use crate::ledger;
use crate::ledger::WorktreeContext;
use crate::scope::PathCase;
use crate::session;

/// The longest time one quiet answer stands without a complete check.
const NOTE_LIFETIME: Duration = Duration::from_mins(5);
/// The directories under the common Git directory that hold branches and remote branches.
const BRANCH_DIRECTORIES: [&str; 2] = ["refs/heads", "refs/remotes"];
/// The other common Git files that hold references, in both reference formats.
const REFERENCE_FILES: [&str; 2] = ["packed-refs", "reftable/tables.list"];
/// The common Git directory that has one entry for each linked worktree.
const WORKTREES_DIRECTORY: &str = "worktrees";
/// The file in each entry of [`WORKTREES_DIRECTORY`] that names the folder of the worktree.
const WORKTREE_FOLDER_FILE: &str = "gitdir";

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
    state:      StateDigest,
    written_at: SystemTime,
}

impl<'reader> ObservedState<'reader> {
    /// Read the state of the worktree this process has entered.
    ///
    /// `None` means that some part has no certain value, so no note applies and none is written.
    pub(super) fn read(reader: &'reader HookReader) -> Option<Self> {
        let directory = session::command_directory().ok()?;
        let worktree_context = WorktreeContext::discover(&directory).ok()?;
        let digest = StateDigest::read(reader, &worktree_context)?;
        Some(Self {
            reader,
            worktree_context,
            digest,
        })
    }

    /// Whether this reader got a quiet answer for exactly this state within [`NOTE_LIFETIME`].
    pub(super) fn has_quiet_answer(&self) -> bool {
        fs::read(self.note_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<QuietNote>(&bytes).ok())
            .is_some_and(|quiet_note| {
                quiet_note.state == self.digest
                    && SystemTime::now()
                        .duration_since(quiet_note.written_at)
                        .is_ok_and(|age| age <= NOTE_LIFETIME)
            })
    }

    /// Remember a quiet answer when the state did not change while the check ran.
    ///
    /// A change during the check is not certain to be in the answer, so it gets no note.
    pub(super) fn remember_quiet_answer(&self) {
        if StateDigest::read(self.reader, &self.worktree_context) == Some(self.digest) {
            told_record::publish_record(
                &self.note_path(),
                &QuietNote {
                    state:      self.digest,
                    written_at: SystemTime::now(),
                },
            );
        }
    }

    fn note_path(&self) -> PathBuf {
        self.reader
            .quiet_note_path(&self.worktree_context.ledger_directory())
    }
}

impl StateDigest {
    fn read(reader: &HookReader, worktree_context: &WorktreeContext) -> Option<Self> {
        let administrative_directory = worktree_context.administrative_directory();
        if matches!(
            WorktreeSettlement::observe(administrative_directory),
            WorktreeSettlement::GitOperationInProgress
        ) {
            return None;
        }
        let mut state = StateHasher(Sha256::new());
        state.program(&std::env::current_exe().ok()?)?;
        state.part(&reader.identity());
        state.caller(reader, worktree_context)?;
        state.journal(&worktree_context.journal_path())?;
        state.part(&fs::read(administrative_directory.join("HEAD")).ok()?);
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

    use sha2::Digest as _;
    use sha2::Sha256;

    use super::StateDigest;
    use super::StateHasher;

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
    fn another_program_changes_the_digest() {
        let directory = tempfile::tempdir().expect("a scratch directory");
        let digest_of = |name: &str| {
            let program = directory.path().join(name);
            std::fs::write(&program, "program").expect("write the program");
            let mut state = StateHasher(Sha256::new());
            state.program(&program).expect("read the program identity");
            StateDigest(state.0.finalize().into())
        };

        assert_ne!(digest_of("installed"), digest_of("replacement"));
    }

    #[test]
    fn a_removed_program_gives_no_digest() {
        let directory = tempfile::tempdir().expect("a scratch directory");
        let mut state = StateHasher(Sha256::new());

        assert!(state.program(&directory.path().join("removed")).is_none());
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
