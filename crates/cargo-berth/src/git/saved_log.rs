//! Save the complete output of a slow path log.

use std::fmt::Write as _;
use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Read as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::process::Output;

use sha2::Digest as _;
use sha2::Sha256;

use super::child;
use super::command;
use super::command::GitReply;
use super::constants::GIT_EXCLUDE_REVISION_PREFIX;
use super::constants::GIT_PATHSPEC_SEPARATOR;
use super::constants::GIT_SYMMETRIC_RANGE_INFIX;
use super::constants::HISTORY_LOG_DIRECTORY;
use super::constants::LOG_ANSWER_VERSION;
use super::constants::MAXIMUM_LOG_BYTES;
use super::constants::MAXIMUM_SAVED_LOGS;
use super::constants::SUBMODULE_FILE;
use super::merge_settings;
use super::object::CommitObjectResolution;
use super::read;
use super::read::CommitRepositoryReader;
use super::read::RepositoryRead;
use crate::ids::GitObjectId;
use crate::ledger::publication;

/// The file for one command with fixed revisions and known settings.
#[derive(Eq)]
pub(super) struct SavedLog {
    arguments: Vec<String>,
    file:      PathBuf,
}

impl PartialEq for SavedLog {
    // The file identifies the question even when Git receives the exclusions in another order.
    fn eq(&self, other: &Self) -> bool { self.file == other.file }
}

impl SavedLog {
    pub(super) fn prepare(root: &Path, arguments: &[String]) -> Option<Self> {
        let reader = CommitRepositoryReader::new(root);
        let RepositoryRead::InProcess(repository) = reader.repository().ok()? else {
            return None;
        };
        read::check_history_settings(repository).ok()?;
        // A submodule can have local ignore rules outside the configuration of this repository.
        if root.join(SUBMODULE_FILE).try_exists().ok()?
            || repository
                .index_or_empty()
                .ok()?
                .entry_by_path(SUBMODULE_FILE.into())
                .is_some()
            || repository
                .head_tree()
                .ok()?
                .lookup_entry_by_path(SUBMODULE_FILE)
                .ok()?
                .is_some()
        {
            return None;
        }
        let settings =
            merge_settings::log_settings(repository.config_snapshot().plumbing()).ok()?;
        let arguments = resolve_revisions(&reader, arguments)?;
        let mut question = Sha256::new();
        question.update(LOG_ANSWER_VERSION.to_le_bytes());
        question.update(settings);
        for argument in ordered_arguments(&arguments) {
            question.update(argument.len().to_le_bytes());
            question.update(argument.as_bytes());
        }
        let directory = repository.common_dir().join(HISTORY_LOG_DIRECTORY);
        Some(Self {
            arguments,
            file: directory.join(hex(&question.finalize())),
        })
    }

    pub(super) const fn arguments(&self) -> &[String] { self.arguments.as_slice() }

    pub(super) fn reply(&self, root: &Path) -> Option<GitReply> {
        let mut file = File::open(&self.file).ok()?;
        let mut header = [0; Self::HEADER_BYTES];
        file.read_exact(&mut header).ok()?;
        let mut stdout = Vec::new();
        file.take(u64::try_from(MAXIMUM_LOG_BYTES).ok()? + 1)
            .read_to_end(&mut stdout)
            .ok()?;
        if stdout.len() > MAXIMUM_LOG_BYTES || header.as_slice() != Self::header(&stdout).as_bytes()
        {
            return None;
        }
        let mut command = command::git_command(root).ok()?;
        command.args(&self.arguments);
        Some(GitReply {
            source: child::description(&command),
            output: Output {
                status: ExitStatus::default(),
                stdout,
                stderr: Vec::new(),
            },
        })
    }

    const DIGEST_DIGITS: usize = 64;
    const HEADER_BYTES: usize = Self::DIGEST_DIGITS + 1;

    fn header(stdout: &[u8]) -> String {
        let mut header = hex(&Sha256::digest(stdout));
        header.push('\n');
        header
    }

    pub(super) fn save(&self, stdout: &[u8]) {
        let Some(directory) = self.file.parent() else {
            return;
        };
        if stdout.len() > MAXIMUM_LOG_BYTES || fs::create_dir_all(directory).is_err() {
            return;
        }
        let mut bytes = Self::header(stdout).into_bytes();
        bytes.extend_from_slice(stdout);
        publication::publish_bytes(&self.file, &bytes);
        drop(trim(directory));
    }
}

/// Only exclusions come from an unordered set. Keep the original order for Git.
pub(super) fn ordered_arguments(arguments: &[String]) -> Vec<&str> {
    let mut ordered = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    for exclusions in ordered.split_mut(|arg| !arg.starts_with(GIT_EXCLUDE_REVISION_PREFIX)) {
        exclusions.sort_unstable();
    }
    ordered
}

/// Each commit ID fixes its content, so the loss of an older object leaves the reply valid.
fn resolve_revisions(
    reader: &CommitRepositoryReader<'_>,
    arguments: &[String],
) -> Option<Vec<String>> {
    let mut arguments = arguments.to_vec();
    let end = arguments
        .iter()
        .position(|argument| argument == GIT_PATHSPEC_SEPARATOR)?;
    for revision in arguments[..end].iter_mut().rev() {
        if let Some(excluded) = revision.strip_prefix(GIT_EXCLUDE_REVISION_PREFIX) {
            resolve(reader, excluded)?;
            continue;
        }
        if let Some((start, branch)) = revision.split_once(GIT_SYMMETRIC_RANGE_INFIX) {
            let start = resolve(reader, start)?;
            let tip = resolve(reader, branch)?;
            *revision = format!("{start}{GIT_SYMMETRIC_RANGE_INFIX}{tip}");
        } else {
            resolve(reader, revision)?;
        }
        return Some(arguments);
    }
    None
}

fn resolve(reader: &CommitRepositoryReader<'_>, revision: &str) -> Option<GitObjectId> {
    let RepositoryRead::InProcess(CommitObjectResolution::Resolved(id)) =
        reader.commit(revision).ok()?
    else {
        return None;
    };
    Some(id)
}

fn hex(bytes: &[u8]) -> String {
    let mut digest = String::with_capacity(SavedLog::DIGEST_DIGITS);
    for byte in bytes {
        let _ = write!(digest, "{byte:02x}");
    }
    digest
}

/// Ignore temporary files that another writer can still publish.
fn trim(directory: &Path) -> io::Result<()> {
    let mut records = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let name = entry.file_name();
        if name.len() == SavedLog::DIGEST_DIGITS
            && name.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit)
        {
            match entry.metadata() {
                Ok(metadata) => records.push((metadata.modified()?, entry.path())),
                Err(error) if error.kind() == ErrorKind::NotFound => {},
                Err(error) => return Err(error),
            }
        }
    }
    records.sort_unstable();
    for (_, path) in records.into_iter().rev().skip(MAXIMUM_SAVED_LOGS) {
        if let Err(error) = fs::remove_file(path)
            && error.kind() != ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use std::fs;
    use std::fs::File;
    use std::time::Duration;

    use super::HISTORY_LOG_DIRECTORY;
    use crate::git::GitError;
    use crate::git::fixture;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PRIMARY_PATH;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::SECONDARY_PATH;
    use crate::git::paths;
    use crate::git::reachability::PathLogRange;
    use crate::git::slow_log_fixture;
    use crate::git::timing::GitWork;
    use crate::git::timing::LAST_EXIT;
    use crate::git::timing::LogKind;
    use crate::git::timing::LogReason;
    use crate::git::timing::PathLogHistory;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationScopePath;
    use crate::worktree::WorktreeHead;

    fn removal(
        fixture: &PatchEquivalenceFixture,
        start: &GitObjectId,
        path: &str,
    ) -> FixtureResult<Vec<ReservationScopePath>> {
        let branch = "refs/heads/main".parse()?;
        let files = vec![path.parse()?];
        LAST_EXIT.set((Duration::MAX, GitWork::Lifetime));
        Ok(paths::files_without_commits_since(
            fixture.root(),
            start,
            &branch,
            files,
            LogReason::Requested,
            &WorktreeHead::Unavailable,
        )?)
    }

    #[test]
    fn both_exclusion_orders_share_one_saved_log() -> FixtureResult {
        slow_log_fixture::with_slow_logs("both_exclusion_orders_share_one_saved_log", || {
            let directory = tempfile::tempdir()?;
            let root = directory.path();
            let commits = fixture::import_commits(
                root,
                &[
                    (&[], &[]),
                    (&[], &[]),
                    (&[1, 2], &[(PRIMARY_PATH, "merge")]),
                ],
            )?;
            let [left, right, target] = commits.as_slice() else {
                return Err("expected two parents and a merge".into());
            };
            let files = [PRIMARY_PATH.parse()?];
            let read = |excluded| -> FixtureResult<Vec<u8>> {
                LAST_EXIT.set((Duration::MAX, GitWork::Lifetime));
                let reply = paths::incursion_path_log(
                    root,
                    target,
                    &PathLogRange {
                        excluded,
                        commits: Some(1),
                    },
                    &files,
                    PathLogHistory::Simplified,
                    LogKind::UnitWrites,
                    LogReason::Requested,
                )?
                .success()?;
                Ok(reply.output.stdout)
            };
            let first = read(vec![left.clone(), right.clone()])?;
            assert_ne!(LAST_EXIT.get().0, Duration::MAX);
            assert_eq!(read(vec![right.clone(), left.clone()])?, first);
            assert_eq!(LAST_EXIT.get().0, Duration::MAX);
            let logs = root.join(".git").join(HISTORY_LOG_DIRECTORY);
            assert_eq!(fs::read_dir(logs)?.count(), 1);
            Ok(())
        })
    }

    #[test]
    fn a_new_tip_branch_move_path_or_start_runs_git_again() -> FixtureResult {
        slow_log_fixture::with_slow_logs(
            "a_new_tip_branch_move_path_or_start_runs_git_again",
            || {
                let fixture = PatchEquivalenceFixture::new()?;
                let start = &fixture.phase_start_head;
                let read = |base, path| -> FixtureResult<Duration> {
                    removal(&fixture, base, path)?;
                    Ok(LAST_EXIT.get().0)
                };
                assert_ne!(read(start, PRIMARY_PATH)?, Duration::MAX);
                assert_eq!(read(start, PRIMARY_PATH)?, Duration::MAX);
                fixture.write(PRIMARY_PATH, "first change")?;
                let next = fixture.commit("change")?;
                assert_ne!(read(start, PRIMARY_PATH)?, Duration::MAX);
                assert_ne!(read(start, SECONDARY_PATH)?, Duration::MAX);
                assert_ne!(read(&next, PRIMARY_PATH)?, Duration::MAX);
                fixture.write(PRIMARY_PATH, "other change")?;
                let other = fixture.commit("other")?;
                fixture.reset_to(&next)?;
                assert_eq!(read(start, PRIMARY_PATH)?, Duration::MAX);
                fixture.git(&["update-ref", "refs/heads/main", &other.to_string()])?;
                assert_ne!(read(start, PRIMARY_PATH)?, Duration::MAX);
                Ok(())
            },
        )
    }

    #[test]
    fn damage_or_a_replacement_ref_requires_git() -> FixtureResult {
        slow_log_fixture::with_slow_logs("damage_or_a_replacement_ref_requires_git", || {
            let fixture = PatchEquivalenceFixture::new()?;
            let start = &fixture.phase_start_head;
            fixture.write(PRIMARY_PATH, "change")?;
            let tip = fixture.commit("change")?;
            let read = || removal(&fixture, start, PRIMARY_PATH);
            let expected = read()?;
            let directory = fixture.root().join(".git").join(HISTORY_LOG_DIRECTORY);
            let path = fs::read_dir(directory)?.next().ok_or("no record")??.path();
            let mut bytes = fs::read(&path)?;
            *bytes.last_mut().ok_or("no reply")? ^= 1;
            fs::write(&path, &bytes)?;
            assert_eq!(read()?, expected);
            assert_ne!(LAST_EXIT.get().0, Duration::MAX);
            File::options().write(true).open(&path)?.set_len(1)?;
            assert_eq!(read()?, expected);
            assert_ne!(LAST_EXIT.get().0, Duration::MAX);
            assert_eq!(read()?, expected);
            assert_eq!(LAST_EXIT.get().0, Duration::MAX);
            fixture.reset_to_phase_start()?;
            fixture.write(SECONDARY_PATH, "other change")?;
            let replacement = fixture.commit("other change")?;
            fixture.reset_to(&tip)?;
            fixture.git(&["replace", &tip.to_string(), &replacement.to_string()])?;
            assert_eq!(read()?.len(), 1);
            assert_ne!(LAST_EXIT.get().0, Duration::MAX);
            Ok(())
        })
    }

    #[test]
    fn a_lost_start_commit_still_gives_the_git_error() -> FixtureResult {
        slow_log_fixture::with_slow_logs("a_lost_start_commit_still_gives_the_git_error", || {
            let fixture = PatchEquivalenceFixture::new()?;
            let start = &fixture.phase_start_head;
            fixture.write(PRIMARY_PATH, "change")?;
            fixture.commit("change")?;
            let read = || removal(&fixture, start, PRIMARY_PATH);
            let original = read()?;
            assert_eq!(read()?, original);
            assert_eq!(LAST_EXIT.get().0, Duration::MAX);
            let id = start.to_string();
            let (prefix, suffix) = id.split_at(2);
            fs::remove_file(
                fixture
                    .root()
                    .join(".git/objects")
                    .join(prefix)
                    .join(suffix),
            )?;
            let error = read().err().ok_or("expected Git failure")?;
            assert!(matches!(
                error.downcast_ref::<GitError>(),
                Some(GitError::CommandFailed { .. })
            ));
            assert_ne!(LAST_EXIT.get().0, Duration::MAX);
            Ok(())
        })
    }
}

#[cfg(test)]
mod retention_tests {
    use std::fs;
    use std::fs::File;
    use std::time::SystemTime;

    use super::MAXIMUM_LOG_BYTES;
    use super::MAXIMUM_SAVED_LOGS;
    use super::SavedLog;
    use crate::git::fixture::FixtureResult;

    #[test]
    fn only_the_newest_small_replies_stay() -> FixtureResult {
        let temporary = tempfile::tempdir()?;
        let directory = temporary.path();
        let width = SavedLog::DIGEST_DIGITS;
        let record = |number: usize| SavedLog {
            arguments: Vec::new(),
            file:      directory.join(format!("{number:0width$x}")),
        };
        let oldest = record(0);
        oldest.save(&vec![0; MAXIMUM_LOG_BYTES + 1]);
        assert!(!oldest.file.try_exists()?);
        oldest.save(b"old");
        File::open(&oldest.file)?.set_modified(SystemTime::UNIX_EPOCH)?;
        for number in 1..MAXIMUM_SAVED_LOGS {
            record(number).save(b"more");
        }
        assert!(oldest.file.try_exists()?);
        record(MAXIMUM_SAVED_LOGS).save(b"new");
        assert!(!oldest.file.try_exists()?);
        assert_eq!(fs::read_dir(directory)?.count(), MAXIMUM_SAVED_LOGS);
        Ok(())
    }
}
