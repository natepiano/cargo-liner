//! Resolving revision expressions to commit objects, and reading whether those
//! objects are still present.
//!
//! Every cluster in this module starts from one of these two questions, so the
//! resolution types live here rather than inside any one of them.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::mpsc::Receiver;

use super::child;
use super::child::ChildProcess;
use super::command;
use super::command::GitReply;
use super::constants::GIT_AMBIGUOUS_OBJECT_SUFFIX;
use super::constants::GIT_BATCH_CHECK_OBJECT_FORMAT_ARG;
use super::constants::GIT_BRANCH_CONFIGURATION_SECTION;
use super::constants::GIT_BRANCH_MERGE_KEY;
use super::constants::GIT_BRANCH_REMOTE_KEY;
use super::constants::GIT_BRANCH_UPSTREAM_FORMAT_ARG;
use super::constants::GIT_CAT_FILE_COMMAND;
use super::constants::GIT_COMMAND_DEADLINE;
use super::constants::GIT_COMMIT_OBJECT_TYPE;
use super::constants::GIT_COMMIT_PEEL_SUFFIX;
use super::constants::GIT_CONFIG_COMMAND;
use super::constants::GIT_CONFIG_GET_REGEXP_ARG;
use super::constants::GIT_FOLLOWED_BRANCH_KEY_PATTERN;
use super::constants::GIT_FOR_EACH_REF_COMMAND;
use super::constants::GIT_LOCAL_BRANCH_REF_PREFIX;
use super::constants::GIT_MISSING_OBJECT_SUFFIX;
use super::constants::GIT_NUL_TERMINATED_ARG;
use super::constants::GIT_QUIET_ARG;
use super::constants::GIT_REMOTE_ADDRESS_KEY;
use super::constants::GIT_REMOTE_CONFIGURATION_SECTION;
use super::constants::GIT_REV_PARSE_COMMAND;
use super::constants::GIT_SHOW_REF_VERIFY_ARG;
use super::constants::GIT_SHOW_REF_VERIFY_MISSING_EXIT_CODE;
use super::constants::GIT_TRACKING_REF_PREFIX;
use super::error::GitError;
use super::error::GitOutputSource;
use super::protocol::LineExchange;
use super::read;
use super::read::CommitRepositoryReader;
use super::read::GitReadRequirement;
use super::read::RepositoryRead;
use super::refs::GIT_SHOW_REF_COMMAND;
use super::refs::IntegrationProofRef;
use crate::ids::GitObjectId;
use crate::ledger::FullRefName;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum CommitObjectResolution {
    Resolved(GitObjectId),
    Missing,
    Ambiguous,
    WrongType { object_type: String },
}

impl CommitObjectResolution {
    pub(super) fn required(self, root: &Path, expression: &str) -> Result<GitObjectId, GitError> {
        match self {
            Self::Resolved(object_id) => Ok(object_id),
            Self::Missing => Err(GitError::MissingCommitExpression {
                root:       root.to_owned(),
                expression: expression.to_owned(),
            }),
            Self::Ambiguous => Err(GitError::AmbiguousCommitExpression {
                root:       root.to_owned(),
                expression: expression.to_owned(),
            }),
            Self::WrongType { object_type } => Err(GitError::WrongCommitExpressionType {
                root: root.to_owned(),
                expression: expression.to_owned(),
                object_type,
            }),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum CommitAvailability {
    Available,
    ObjectUnknown,
}

pub(super) fn object_id(repository_root: &Path, revision: &str) -> Result<GitObjectId, GitError> {
    let reply = command::query(repository_root, [GIT_REV_PARSE_COMMAND, revision])?.success()?;
    let output = reply.output;
    let source = GitOutputSource::Child(&reply.source);
    source.object_id(source.text(output.stdout)?.trim())
}

/// One operation's object classifier. The child is owned until the operation ends;
/// workers serialize complete request/response pairs through the same pipe.
pub(super) struct CommitObjectReader {
    process: Mutex<CommitObjectProcess>,
}

struct CommitObjectProcess {
    child:       ChildProcess,
    pipes:       LineExchange,
    diagnostics: Receiver<io::Result<Vec<u8>>>,
}

impl CommitObjectReader {
    pub(super) fn open(repository_root: &Path) -> Result<Self, GitError> {
        let mut child = command::spawn_with_piped_output(
            command::git_command(repository_root)
                .map_err(GitError::Io)?
                .args([GIT_CAT_FILE_COMMAND, GIT_BATCH_CHECK_OBJECT_FORMAT_ARG])
                .stdin(Stdio::piped()),
        )
        .map_err(GitError::Io)?;
        child.start_requests();
        // These streams were piped above. Convert the standard library's optional
        // handles at this boundary, before publishing the running reader.
        let streams = {
            let pipes = child.child_mut();
            (pipes.stdin.take(), pipes.stdout.take(), pipes.stderr.take())
        };
        let (Some(input), Some(output), Some(diagnostics)) = streams else {
            return Err(child.git_error(io::Error::other("missing pipe for the object reader")));
        };
        Ok(Self {
            process: Mutex::new(CommitObjectProcess {
                pipes: LineExchange::new(input, output).map_err(|error| child.git_error(error))?,
                diagnostics: child::drain(Some(diagnostics))
                    .map_err(|error| child.git_error(error))?,
                child,
            }),
        })
    }

    pub(super) fn resolve(
        &self,
        expressions: &[String],
    ) -> Result<Vec<CommitObjectResolution>, GitError> {
        let mut process = self.process.lock().map_err(|error| {
            error
                .get_ref()
                .child
                .git_error(io::Error::other("object reader lock was poisoned"))
        })?;
        expressions
            .iter()
            .map(|expression| process.resolve(expression))
            .collect()
    }
}

impl CommitObjectProcess {
    fn resolve(&mut self, expression: &str) -> Result<CommitObjectResolution, GitError> {
        // A newline is the batch protocol boundary, never part of an expression.
        if expression.contains(['\n', '\r']) || expression.contains("@{") {
            return Err(GitError::InvalidObjectExpression {
                source:     self.child.command().into(),
                expression: expression.to_owned(),
            });
        }
        let line = match self
            .child
            .exchange(&self.pipes, expression, GIT_COMMAND_DEADLINE)
        {
            Ok(line) => line,
            // Git may close stdin before the protocol worker writes its request.
            // Preserve its repository diagnostic just as stdout EOF does.
            Err(error) if error.kind() == ErrorKind::BrokenPipe => return self.ended_reader(),
            Err(error) => return Err(self.child.git_error(error)),
        };
        if line.is_empty() {
            return self.ended_reader();
        }
        commit_object_resolution(
            GitOutputSource::Child(self.child.command()),
            line.trim_end_matches('\n'),
        )
    }

    fn ended_reader(&mut self) -> Result<CommitObjectResolution, GitError> {
        let deadline = self.child.output_deadline(GIT_COMMAND_DEADLINE);
        let status = self
            .child
            .wait(GIT_COMMAND_DEADLINE)
            .map_err(|error| self.child.git_error(error))?;
        let completion = self
            .child
            .finish_output()
            .map_err(|error| self.child.git_error(error))?;
        let stderr = completion
            .receive(&deadline, &self.diagnostics)
            .map_err(|error| self.child.git_error(error))?;
        completion
            .check(self.child.command())
            .map_err(|error| self.child.git_error(error))?;
        Err(reader_failure(self.child.command(), status, &stderr))
    }
}

fn reader_failure(command: &str, status: ExitStatus, stderr: &[u8]) -> GitError {
    GitError::CommandFailed {
        command: command.to_owned(),
        stderr:  if stderr.is_empty() {
            format!("object reader ended with {status}")
        } else {
            String::from_utf8_lossy(stderr).trim().to_owned()
        },
    }
}

pub(super) fn commit_object_resolution(
    source: GitOutputSource<'_>,
    line: &str,
) -> Result<CommitObjectResolution, GitError> {
    if line.ends_with(GIT_MISSING_OBJECT_SUFFIX) {
        return Ok(CommitObjectResolution::Missing);
    }
    if line.ends_with(GIT_AMBIGUOUS_OBJECT_SUFFIX) {
        return Ok(CommitObjectResolution::Ambiguous);
    }
    let Some((object_id, object_type)) = line.split_once(' ') else {
        return Err(GitError::InvalidBatchObjectLine {
            source: source.description(),
            line:   line.to_owned(),
        });
    };
    if object_type != GIT_COMMIT_OBJECT_TYPE {
        return Ok(CommitObjectResolution::WrongType {
            object_type: object_type.to_owned(),
        });
    }
    source
        .object_id(object_id)
        .map(CommitObjectResolution::Resolved)
}

/// A branch's configured tracking reference, or its explicit lack of an upstream.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum BranchUpstream {
    Configured(FullRefName),
    /// The branch follows a remote branch that no fetch refspec copies.
    /// An explicit fetch keeps the copy under the usual name.
    Unmapped(FullRefName),
    Unconfigured,
}

impl BranchUpstream {
    /// A merge branch that Git gives no tracking reference. `remote` must name a remote:
    /// a branch that follows an address has no name for a copy.
    pub(super) fn unmapped(
        source: GitOutputSource<'_>,
        remote: &str,
        merge: &str,
    ) -> Result<Self, GitError> {
        merge
            .strip_prefix(GIT_LOCAL_BRANCH_REF_PREFIX)
            .map_or(Ok(Self::Unconfigured), |branch| {
                source
                    .reference(&format!("{GIT_TRACKING_REF_PREFIX}{remote}/{branch}"))
                    .map(Self::Unmapped)
            })
    }

    pub(super) fn from_reference(
        source: GitOutputSource<'_>,
        reference: &str,
    ) -> Result<Self, GitError> {
        if reference.is_empty() {
            Ok(Self::Unconfigured)
        } else {
            source.reference(reference).map(Self::Configured)
        }
    }

    /// The ref whose commit proves a merge into the branch.
    pub(super) const fn proof_reference(&self) -> Option<&FullRefName> {
        match self {
            Self::Configured(reference) | Self::Unmapped(reference) => Some(reference),
            Self::Unconfigured => None,
        }
    }
}

/// The remote branch that a local branch follows, as its configuration names it.
pub(super) struct RemoteBranch {
    pub(super) remote:    String,
    pub(super) reference: String,
}

impl RemoteBranch {
    /// Read each local branch that follows a branch of a named remote.
    /// The first merge branch and the last remote decide, as they do in Git.
    pub(super) fn read_all(root: &Path) -> Result<BTreeMap<String, Self>, GitError> {
        let reply = command::query(
            root,
            [
                GIT_CONFIG_COMMAND,
                GIT_NUL_TERMINATED_ARG,
                GIT_CONFIG_GET_REGEXP_ARG,
                GIT_FOLLOWED_BRANCH_KEY_PATTERN,
            ],
        )?;
        // Git exits with 1 when no key matches.
        if reply.output.status.code() == Some(1) {
            return Ok(BTreeMap::new());
        }
        let reply = reply.success()?;
        let text = GitOutputSource::Child(&reply.source).text(reply.output.stdout)?;
        let mut remotes = BTreeSet::new();
        let mut followed = BTreeMap::new();
        let mut merges = BTreeMap::new();
        for (key, value) in text.split('\0').filter_map(|entry| entry.split_once('\n')) {
            let Some((section, name, variable)) = key
                .split_once('.')
                .and_then(|(section, rest)| Some((section, rest.rsplit_once('.')?)))
                .map(|(section, (name, variable))| (section, name, variable))
            else {
                continue;
            };
            match (section, variable) {
                (GIT_REMOTE_CONFIGURATION_SECTION, GIT_REMOTE_ADDRESS_KEY) => {
                    remotes.insert(name);
                },
                (GIT_BRANCH_CONFIGURATION_SECTION, GIT_BRANCH_REMOTE_KEY) => {
                    followed.insert(name, value);
                },
                (GIT_BRANCH_CONFIGURATION_SECTION, GIT_BRANCH_MERGE_KEY) => {
                    merges.entry(name).or_insert(value);
                },
                _ => {},
            }
        }
        Ok(followed
            .into_iter()
            .filter(|(_, remote)| remotes.contains(remote))
            .filter_map(|(branch, remote)| {
                Some((
                    format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{branch}"),
                    Self {
                        remote:    remote.to_owned(),
                        reference: (*merges.get(branch)?).to_owned(),
                    },
                ))
            })
            .collect())
    }
}

type UpstreamReferenceRead = Result<BTreeMap<String, BranchUpstream>, Arc<GitError>>;

/// Shared object queries for one operation, including its post-append repairs.
/// Clones retain the same lazy child; no prepared action can open another one.
#[derive(Clone)]
pub(crate) struct OperationObjectReader {
    repository_root: PathBuf,
    reader:          Arc<OnceLock<Result<CommitObjectReader, Arc<GitError>>>>,
    upstreams:       Arc<OnceLock<UpstreamReferenceRead>>,
}

impl OperationObjectReader {
    pub(super) fn new(repository_root: &Path) -> Self {
        Self {
            repository_root: repository_root.to_path_buf(),
            reader:          Arc::new(OnceLock::new()),
            upstreams:       Arc::new(OnceLock::new()),
        }
    }

    pub(crate) fn root(&self) -> &Path { &self.repository_root }

    /// Read only the upstream that the pass already selected.
    pub(crate) fn observed_upstream(&self, branch: &FullRefName) -> Option<IntegrationProofRef> {
        let upstream = self.upstreams.get()?.as_ref().ok()?.get(branch.as_str())?;
        upstream
            .proof_reference()
            .cloned()
            .map(IntegrationProofRef::Upstream)
    }

    /// Resolve includes, remote fetch mappings and packed references once per operation.
    /// Optional upstream selectors must never enter the persistent batch protocol:
    /// Git treats an unconfigured selector as fatal, rather than a missing object.
    pub(super) fn upstream_references(
        &self,
    ) -> Result<&BTreeMap<String, BranchUpstream>, GitError> {
        self.upstreams
            .get_or_init(|| self.read_upstream_references().map_err(Arc::new))
            .as_ref()
            .map_err(|failure| GitError::SnapshotReadFailed(Arc::clone(failure)))
    }

    fn read_upstream_references(&self) -> Result<BTreeMap<String, BranchUpstream>, GitError> {
        read::upstreams(&self.repository_root)?.or_git(|| {
            let reply = command::query(
                &self.repository_root,
                [
                    GIT_FOR_EACH_REF_COMMAND,
                    GIT_BRANCH_UPSTREAM_FORMAT_ARG,
                    GIT_LOCAL_BRANCH_REF_PREFIX,
                ],
            )?
            .success()?;
            let mut upstreams = Self::decode_upstreams(reply)?;
            if upstreams
                .values()
                .any(|upstream| *upstream == BranchUpstream::Unconfigured)
            {
                for (branch, merged) in RemoteBranch::read_all(&self.repository_root)? {
                    if let Some(upstream) = upstreams.get_mut(&branch)
                        && *upstream == BranchUpstream::Unconfigured
                    {
                        *upstream = BranchUpstream::unmapped(
                            GitOutputSource::InProcess(GIT_CONFIG_COMMAND, &self.repository_root),
                            &merged.remote,
                            &merged.reference,
                        )?;
                    }
                }
            }
            Ok(upstreams)
        })
    }

    pub(super) fn decode_upstreams(
        reply: GitReply,
    ) -> Result<BTreeMap<String, BranchUpstream>, GitError> {
        let output = reply.output;
        let source = GitOutputSource::Child(&reply.source);
        let text = source.text(output.stdout)?;
        text.lines()
            .map(|line| {
                line.split_once('\0')
                    .ok_or_else(|| GitError::InvalidBatchObjectLine {
                        source: source.description(),
                        line:   line.to_owned(),
                    })
                    .and_then(|(branch, upstream)| {
                        BranchUpstream::from_reference(source, upstream)
                            .map(|upstream| (branch.to_owned(), upstream))
                    })
            })
            .collect()
    }

    pub(super) fn resolve(
        &self,
        expressions: &[String],
    ) -> Result<Vec<CommitObjectResolution>, GitError> {
        let reader = read::CommitRepositoryReader::new(&self.repository_root);
        let mut resolutions = Vec::new();
        for expression in expressions {
            match reader.commit(expression)? {
                RepositoryRead::InProcess(resolution) => resolutions.push(resolution),
                RepositoryRead::GitRequired(requirement) => {
                    if self.git_reference_is_missing(&reader, expression, requirement)? {
                        resolutions.push(CommitObjectResolution::Missing);
                    } else {
                        resolutions.extend(
                            requirement.execute(|| {
                                self.resolve_with_git(std::slice::from_ref(expression))
                            })?,
                        );
                    }
                },
            }
        }
        Ok(resolutions)
    }

    fn git_reference_is_missing(
        &self,
        reader: &CommitRepositoryReader<'_>,
        expression: &str,
        requirement: GitReadRequirement,
    ) -> Result<bool, GitError> {
        let Some(name) = read::full_reference_name(expression) else {
            return Ok(false);
        };
        if requirement == GitReadRequirement::RevisionExpression
            || matches!(reader.repository()?, RepositoryRead::InProcess(_))
        {
            return Ok(false);
        }
        let reply = command::query(
            &self.repository_root,
            [
                GIT_SHOW_REF_COMMAND,
                GIT_SHOW_REF_VERIFY_ARG,
                GIT_QUIET_ARG,
                name,
            ],
        )?;
        Ok(reply.output.status.code() == Some(GIT_SHOW_REF_VERIFY_MISSING_EXIT_CODE))
    }

    fn resolve_with_git(
        &self,
        expressions: &[String],
    ) -> Result<Vec<CommitObjectResolution>, GitError> {
        self.reader
            .get_or_init(|| CommitObjectReader::open(&self.repository_root).map_err(Arc::new))
            .as_ref()
            .map_err(|failure| GitError::SnapshotReadFailed(Arc::clone(failure)))?
            .resolve(expressions)
    }

    /// Resolve one commit expression through this operation's existing child.
    pub(crate) fn commit(&self, expression: &str) -> Result<GitObjectId, GitError> {
        let resolutions = self.resolve(&[expression.to_owned()])?;
        resolutions.into_iter().next().map_or_else(
            || {
                Err(GitError::InvalidBatchObjectCount {
                    root:     self.repository_root.clone(),
                    expected: 1,
                    actual:   0,
                })
            },
            |resolution| resolution.required(self.root(), expression),
        )
    }

    /// The first of `commits` that the repository does not have. A failed read names no commit.
    pub(crate) fn first_missing_commit<'commit>(
        &self,
        commits: &[&'commit GitObjectId],
    ) -> Option<&'commit GitObjectId> {
        commits.iter().copied().find(|commit| {
            matches!(
                self.commit(&commit.to_string()),
                Err(GitError::MissingCommitExpression { .. })
            )
        })
    }

    pub(super) fn commit_availability(
        &self,
        object_ids: &[GitObjectId],
    ) -> Result<Vec<CommitAvailability>, GitError> {
        let expressions = object_ids
            .iter()
            .map(|object_id| format!("{object_id}{GIT_COMMIT_PEEL_SUFFIX}"))
            .collect::<Vec<_>>();
        let resolutions = self.resolve(&expressions)?;
        Ok(resolutions
            .into_iter()
            .map(|resolution| match resolution {
                CommitObjectResolution::Resolved(_) => CommitAvailability::Available,
                CommitObjectResolution::Missing
                | CommitObjectResolution::Ambiguous
                | CommitObjectResolution::WrongType { .. } => CommitAvailability::ObjectUnknown,
            })
            .collect())
    }

    pub(crate) fn commit_is_available(&self, object_id: &GitObjectId) -> Result<bool, GitError> {
        Ok(matches!(
            self.commit_availability(std::slice::from_ref(object_id))?
                .as_slice(),
            [CommitAvailability::Available]
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;

    use tempfile::tempdir;

    use super::CommitObjectReader;
    use super::CommitObjectResolution;
    use super::GitError;
    use super::GitOutputSource;
    use super::child;
    use super::command;
    use super::commit_object_resolution;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::ids::GitObjectId;

    #[test]
    fn object_reader_reports_the_exit_status() {
        let status = std::process::ExitStatus::from_raw(23 << 8);
        assert_eq!(
            super::reader_failure("git cat-file at /repo", status, &[]).to_string(),
            format!("git cat-file at /repo failed: object reader ended with {status}")
        );
        assert_eq!(
            super::reader_failure("git cat-file at /repo", status, b"denied").to_string(),
            "git cat-file at /repo failed: denied"
        );
    }

    #[test]
    fn concurrent_history_reads_finish_while_the_object_reader_remains_open() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let repository =
            std::sync::Arc::new(crate::git::RepositorySnapshot::discover(fixture.root())?);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(5));
        let (completed, progress) = std::sync::mpsc::channel();
        for _ in 0..4 {
            let repository = std::sync::Arc::clone(&repository);
            let barrier = std::sync::Arc::clone(&barrier);
            let completed = completed.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let output = super::command::git_output(
                    repository.repository_root(),
                    ["rev-list", "--parents", "HEAD"],
                );
                let success =
                    output.is_ok_and(|output| output.status.success() && !output.stdout.is_empty());
                let _ = completed.send(success);
            });
        }
        barrier.wait();
        let head = repository.head_object_id()?.clone();
        for _ in 0..4 {
            assert!(
                progress.recv_timeout(std::time::Duration::from_secs(3))?,
                "history read should succeed"
            );
        }
        assert_eq!(repository.object_reader().commit("HEAD")?, head);
        Ok(())
    }

    #[test]
    fn operation_object_reader_shares_packed_branch_and_head_queries() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["pack-refs", "--all"])?;
        let snapshot = crate::git::RepositorySnapshot::discover(fixture.root())?;
        let head = snapshot.head_object_id()?.clone();
        let objects = snapshot.object_reader();
        assert!(
            objects.reader.get().is_none(),
            "the exact HEAD read needs no Git child"
        );
        assert!(objects.commit_is_available(&head)?);
        let child_id = || -> Result<u32, Box<dyn std::error::Error>> {
            let reader = objects
                .reader
                .get()
                .ok_or("object child was not started")?
                .as_ref()
                .map_err(ToString::to_string)?;
            Ok(reader
                .process
                .lock()
                .map_err(|error| error.to_string())?
                .child
                .child_mut()
                .id())
        };
        assert!(
            objects.reader.get().is_none(),
            "exact object availability needs no child"
        );
        assert_eq!(objects.commit("HEAD~0")?, head);
        let first_child = child_id()?;
        assert_eq!(crate::git::branch_object_id(&objects, "main")?, head);
        assert!(matches!(
            crate::git::branch_object_id(&objects, "absent-branch"),
            Err(GitError::MissingCommitExpression { .. })
        ));
        assert_eq!(snapshot.head_object_id()?, &head);
        assert_eq!(child_id()?, first_child);
        Ok(())
    }

    #[test]
    fn missing_upstream_preserves_later_included_and_packed_upstream_queries() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&[
            "update-ref",
            "refs/remotes/origin/main",
            &fixture.phase_start_head.to_string(),
        ])?;
        fixture.git(&["branch", "no-upstream"])?;
        fixture.git(&["pack-refs", "--all"])?;
        let configuration = fixture.root().join(".git/upstream.conf");
        std::fs::write(
            &configuration,
            "[remote \"origin\"]\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n",
        )?;
        fixture.git(&["config", "include.path", "upstream.conf"])?;
        let repository = crate::git::RepositorySnapshot::discover(fixture.root())?;
        let head = repository.head_object_id()?.clone();
        let objects = repository.object_reader();
        let child_id = || -> Result<u32, Box<dyn std::error::Error>> {
            let reader = objects
                .reader
                .get()
                .ok_or("object child was not started")?
                .as_ref()
                .map_err(ToString::to_string)?;
            Ok(reader
                .process
                .lock()
                .map_err(|error| error.to_string())?
                .child
                .child_mut()
                .id())
        };
        assert!(
            objects.reader.get().is_none(),
            "exact HEAD needs no Git child"
        );
        assert!(objects.commit_is_available(&head)?);
        assert!(
            objects.reader.get().is_none(),
            "exact object availability needs no child"
        );
        assert_eq!(objects.commit("HEAD~0")?, head);
        let child = child_id()?;
        assert!(matches!(
            crate::git::local_target_upstream(&objects, "no-upstream")?,
            crate::git::LocalTargetUpstream::Unavailable
        ));
        assert!(matches!(
            crate::git::local_target_upstream(&objects, "main")?,
            crate::git::LocalTargetUpstream::Available(upstream) if upstream == head
        ));
        fixture.git(&["update-ref", "-d", "refs/remotes/origin/main"])?;
        assert!(matches!(
            crate::git::local_target_upstream(&objects, "main")?,
            crate::git::LocalTargetUpstream::Unavailable
        ));
        assert_eq!(child_id()?, child);
        Ok(())
    }

    #[test]
    fn operation_object_reader_reuses_one_child_for_packed_refs_and_missing_objects()
    -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["pack-refs", "--all"])?;
        let reader = CommitObjectReader::open(fixture.root())?;
        let child = reader
            .process
            .lock()
            .map_err(|error| error.to_string())?
            .child
            .child_mut()
            .id();
        assert_eq!(
            reader.resolve(&["refs/heads/main".to_owned()])?,
            [CommitObjectResolution::Resolved(
                fixture.phase_start_head.clone()
            ),]
        );
        assert_eq!(
            reader.resolve(&[
                "HEAD".to_owned(),
                "HEAD^{tree}".to_owned(),
                UNAVAILABLE_OBJECT_ID.to_owned()
            ])?,
            [
                CommitObjectResolution::Resolved(fixture.phase_start_head),
                CommitObjectResolution::WrongType {
                    object_type: "tree".to_owned(),
                },
                CommitObjectResolution::Missing,
            ]
        );
        assert_eq!(
            reader
                .process
                .lock()
                .map_err(|error| error.to_string())?
                .child
                .child_mut()
                .id(),
            child
        );
        Ok(())
    }

    #[test]
    fn missing_ref_object_and_ancestor_queries_preserve_the_shared_reader() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let reader = CommitObjectReader::open(fixture.root())?;
        for expression in [
            "refs/heads/absent",
            "HEAD~99999",
            "HEAD^{tree}^{commit}",
            UNAVAILABLE_OBJECT_ID,
        ] {
            assert_eq!(
                reader.resolve(&[expression.to_owned()])?,
                [CommitObjectResolution::Missing]
            );
            assert_eq!(
                reader.resolve(&["HEAD".to_owned()])?,
                [CommitObjectResolution::Resolved(
                    fixture.phase_start_head.clone()
                )]
            );
        }
        assert!(
            reader
                .resolve(&["main@{upstream}^{commit}".to_owned()])
                .is_err()
        );
        assert_eq!(
            reader.resolve(&["HEAD".to_owned()])?,
            [CommitObjectResolution::Resolved(fixture.phase_start_head)]
        );
        Ok(())
    }

    #[test]
    fn upstream_read_failure_is_not_a_missing_upstream() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let objects = super::OperationObjectReader::new(directory.path());
        assert!(crate::git::local_target_upstream(&objects, "main").is_err());
        Ok(())
    }

    #[test]
    fn operation_object_reader_survives_snapshot_until_retention_finishes() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let snapshot = crate::git::RepositorySnapshot::discover(fixture.root())?;
        let head = snapshot.head_object_id()?.clone();
        let objects = snapshot.object_reader();
        assert!(
            objects.reader.get().is_none(),
            "the exact HEAD read needs no Git child"
        );
        assert!(objects.commit_is_available(&head)?);
        let child_id = || -> Result<u32, Box<dyn std::error::Error>> {
            let reader = objects
                .reader
                .get()
                .ok_or("object child was not started")?
                .as_ref()
                .map_err(ToString::to_string)?;
            Ok(reader
                .process
                .lock()
                .map_err(|error| error.to_string())?
                .child
                .child_mut()
                .id())
        };
        assert!(
            objects.reader.get().is_none(),
            "exact object availability needs no child"
        );
        assert_eq!(objects.commit("HEAD~0")?, head);
        let first_child = child_id()?;
        drop(snapshot);
        assert!(objects.commit_is_available(&head)?);
        assert!(!objects.commit_is_available(&UNAVAILABLE_OBJECT_ID.parse()?)?);
        assert_eq!(child_id()?, first_child);
        Ok(())
    }

    #[test]
    fn operation_object_reader_keeps_a_failed_repository_distinct_from_a_missing_object()
    -> FixtureResult {
        let directory = tempfile::tempdir()?;
        std::fs::write(
            directory.path().join(".git"),
            "invalid repository locator\n",
        )?;
        let reader = CommitObjectReader::open(directory.path())?;
        let error = reader
            .resolve(&["HEAD".to_owned()])
            .err()
            .ok_or("expected the repository failure")?;
        assert!(
            matches!(error, GitError::CommandFailed { command, stderr } if command == format!("git cat-file at {}",directory.path().display()) && stderr.contains("invalid gitfile format"))
        );
        Ok(())
    }

    #[test]
    fn invalid_batch_input_names_the_reader() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let reader = CommitObjectReader::open(fixture.root())?;
        let error = reader
            .resolve(&["bad\ninput".to_owned()])
            .err()
            .ok_or("expected invalid expression")?;
        assert_eq!(
            error.to_string(),
            format!(
                r#"git cat-file at {}: invalid object expression: "bad\ninput""#,
                fixture.root().display()
            )
        );
        Ok(())
    }

    #[test]
    fn batch_object_records_preserve_every_resolution_failure() -> FixtureResult {
        let directory = tempdir()?;
        let mut query = command::git_command(directory.path())?;
        let description = child::description(query.arg("cat-file"));
        let source = GitOutputSource::Child(&description);
        let incomplete = commit_object_resolution(source, "bad")
            .err()
            .ok_or("expected invalid record")?;
        assert_eq!(
            incomplete.to_string(),
            format!(
                r#"git cat-file at {}: invalid record: "bad""#,
                directory.path().display()
            )
        );
        let error = commit_object_resolution(source, "bad-id commit")
            .err()
            .ok_or("expected invalid batch id")?;
        assert_eq!(
            error.to_string(),
            format!(
                "git cat-file at {}: invalid lowercase full git object identifier: bad-id",
                directory.path().display()
            )
        );
        let object_id = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        assert_eq!(
            commit_object_resolution(source, &format!("{object_id} commit"))?,
            CommitObjectResolution::Resolved(object_id.clone())
        );
        assert_eq!(
            commit_object_resolution(source, "missing-expression missing")?,
            CommitObjectResolution::Missing
        );
        assert_eq!(
            commit_object_resolution(source, "ambiguous-expression ambiguous")?,
            CommitObjectResolution::Ambiguous
        );
        assert_eq!(
            commit_object_resolution(source, &format!("{object_id} tree"))?,
            CommitObjectResolution::WrongType {
                object_type: "tree".to_owned(),
            }
        );
        Ok(())
    }
}
