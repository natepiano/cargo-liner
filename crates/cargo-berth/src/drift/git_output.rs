//! Read-only git invocations and the NUL-delimited path output they return.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::str::FromStr;

use super::constants::INCURSION_RECORD_FIELDS;
use super::ordering;
use crate::git;
use crate::git::GitCommandOutputAvailability;
use crate::git::GitError;
use crate::git::INCURSION_ATTRIBUTION_RECORD_MARKER;
use crate::git::MarkedLogError;
use crate::git::Reachability;
use crate::ids::CommitterTime;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;

/// Whether one phase-start anchor can delimit incursion commit attribution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IncursionAttributionAnchorState {
    /// The phase start exists and is reachable from `HEAD`.
    UsableAncestor,
    /// Git does not have the phase-start object.
    ObjectUnknown,
    /// The phase start exists but is not reachable from `HEAD`.
    NotAncestorOfHead,
}

/// The independent repository read performed by one full drift observation worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FullDriftObservationActivity {
    /// Compare every reservation phase start with the current worktree head.
    PhaseHistory,
    /// Read staged, unstaged, and untracked paths from one coherent Git status.
    WorkingTreeStatus,
}

/// One independent read used to attribute committed incursion paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IncursionAttributionActivity {
    /// Read commits and selected paths from the target history.
    PathLog,
    /// Read phase-range membership from one ancestry graph.
    CommitGraph,
}

impl Display for IncursionAttributionActivity {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::PathLog => "read incursion path history",
            Self::CommitGraph => "read incursion ancestry",
        })
    }
}

impl Display for FullDriftObservationActivity {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::PhaseHistory => "compare phase history",
            Self::WorkingTreeStatus => "read working-tree status",
        })
    }
}

/// The path sets represented by one porcelain working-tree status response.
pub(super) struct WorkingTreeChangePartition {
    pub(super) staged:    Vec<ReservationScopePath>,
    pub(super) unstaged:  Vec<ReservationScopePath>,
    pub(super) untracked: Vec<ReservationScopePath>,
}

impl WorkingTreeChangePartition {
    pub(super) fn tracked(&self) -> Vec<ReservationScopePath> {
        let mut tracked = self
            .staged
            .iter()
            .chain(&self.unstaged)
            .cloned()
            .collect::<Vec<_>>();
        ordering::normalize_paths(&mut tracked);
        tracked
    }
}

impl From<Reachability> for IncursionAttributionAnchorState {
    fn from(reachability: Reachability) -> Self {
        match reachability {
            Reachability::Ancestor => Self::UsableAncestor,
            Reachability::NotAncestor => Self::NotAncestorOfHead,
            Reachability::ObjectUnknown => Self::ObjectUnknown,
        }
    }
}

/// One commit, its committer time, and its selected paths from the batched incursion log.
pub(super) struct IncursionPathCommit {
    pub(super) commit:       GitObjectId,
    pub(super) committed_at: CommitterTime,
    pub(super) subject:      String,
    pub(super) paths:        Vec<ReservationScopePath>,
}

/// A git fingerprint could not be computed or interpreted.
#[derive(Debug)]
pub(super) enum DriftFingerprintError {
    Io(std::io::Error),
    CommandFailed {
        command: String,
        stderr:  String,
    },
    GitOperation(&'static str, PathBuf, Box<GitError>),
    MalformedGitOutput(String),
    NonUtf8Path(String),
    InvalidPath(String),
    Reservation(String),
    WorkerPanicked {
        activity: FullDriftObservationActivity,
    },
    IncursionAttributionWorkerPanicked {
        activity: IncursionAttributionActivity,
    },
}

impl Display for DriftFingerprintError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "Cannot compute drift. {error}"),
            Self::CommandFailed { command, stderr } => write!(
                formatter,
                "git {command} failed while computing drift: {}",
                git::bounded_git_stderr(stderr)
            ),
            Self::GitOperation(step, root, error) => {
                write!(
                    formatter,
                    "Cannot {step} for drift at {}: {error}",
                    root.display()
                )
            },
            Self::MalformedGitOutput(diagnostic) => {
                write!(
                    formatter,
                    "git returned malformed drift output: {diagnostic}"
                )
            },
            Self::NonUtf8Path(diagnostic) => {
                write!(
                    formatter,
                    "git reported a non-UTF-8 drift path: {diagnostic}"
                )
            },
            Self::InvalidPath(diagnostic) => {
                write!(
                    formatter,
                    "git reported an invalid drift path: {diagnostic}"
                )
            },
            Self::Reservation(diagnostic) => formatter.write_str(diagnostic),
            Self::WorkerPanicked { activity } => {
                write!(
                    formatter,
                    "drift observation worker panicked while attempting to {activity}"
                )
            },
            Self::IncursionAttributionWorkerPanicked { activity } => {
                write!(
                    formatter,
                    "drift attribution worker panicked while attempting to {activity}"
                )
            },
        }
    }
}

impl std::error::Error for DriftFingerprintError {}

impl DriftFingerprintError {
    pub(super) fn query_at<'root>(
        query: &'static str,
        root: &'root Path,
    ) -> impl FnOnce(GitError) -> Self + 'root {
        move |error| match error {
            GitError::CommandFailed { command, stderr } => Self::CommandFailed {
                command: format!("{command} at {}", root.display()),
                stderr,
            },
            error => Self::GitOperation(query, root.to_owned(), Box::new(error)),
        }
    }
}

pub(super) fn completed_git_output(
    output_availability: GitCommandOutputAvailability,
    arguments: &[impl AsRef<str>],
) -> Result<Output, DriftFingerprintError> {
    let output = match output_availability {
        GitCommandOutputAvailability::Available(output) => output,
        GitCommandOutputAvailability::Unavailable(error) => {
            return Err(DriftFingerprintError::Io(error));
        },
    };
    if output.status.success() {
        Ok(output)
    } else {
        Err(DriftFingerprintError::CommandFailed {
            command: arguments
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<_>>()
                .join(" "),
            stderr:  String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

pub(super) fn parse_incursion_path_log(
    bytes: &[u8],
) -> Result<Vec<IncursionPathCommit>, DriftFingerprintError> {
    let malformed = DriftFingerprintError::MalformedGitOutput;
    let records = git::marked_log_records::<{ INCURSION_RECORD_FIELDS.len() }>(
        bytes,
        INCURSION_ATTRIBUTION_RECORD_MARKER,
    )
    .map_err(|error| {
        malformed(match error {
            MarkedLogError::MissingMarker => {
                "incursion log record omitted its boundary marker".to_owned()
            },
            MarkedLogError::MissingField { index } => {
                format!(
                    "incursion log ended before its {}",
                    INCURSION_RECORD_FIELDS[index]
                )
            },
        })
    })?;
    records
        .into_iter()
        .map(|record| {
            let [commit_field, committed_at_field, subject_field] = record.fields;
            let commit = std::str::from_utf8(commit_field)
                .map_err(|error| malformed(error.to_string()))?
                .parse::<GitObjectId>()
                .map_err(|error| malformed(error.to_string()))?;
            let committed_at = std::str::from_utf8(committed_at_field)
                .map_err(|error| malformed(error.to_string()))?
                .parse::<CommitterTime>()
                .map_err(|error| malformed(error.to_string()))?;
            let subject = std::str::from_utf8(subject_field)
                .map_err(|error| malformed(error.to_string()))?
                .to_owned();
            let paths = record
                .paths
                .into_iter()
                .map(parse_path)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(IncursionPathCommit {
                commit,
                committed_at,
                subject,
                paths,
            })
        })
        .collect()
}

pub(super) fn parse_phase_committed_paths(
    bytes: &[u8],
    anchors: &[GitObjectId],
) -> Result<HashMap<GitObjectId, Vec<ReservationScopePath>>, DriftFingerprintError> {
    let anchor_set = anchors.iter().cloned().collect::<HashSet<_>>();
    let mut paths_by_anchor = anchors
        .iter()
        .cloned()
        .map(|anchor| (anchor, Vec::new()))
        .collect::<HashMap<_, _>>();
    let fields = nul_fields(bytes);
    let mut index = 0;
    while index < fields.len() {
        let anchor = std::str::from_utf8(fields[index])
            .map_err(|error| DriftFingerprintError::MalformedGitOutput(error.to_string()))?
            .parse::<GitObjectId>()
            .map_err(|error| DriftFingerprintError::MalformedGitOutput(error.to_string()))?;
        if !anchor_set.contains(&anchor) {
            return Err(DriftFingerprintError::MalformedGitOutput(format!(
                "phase diff named an unrequested anchor {anchor}"
            )));
        }
        index += 1;
        let Some(paths) = paths_by_anchor.get_mut(&anchor) else {
            return Err(DriftFingerprintError::MalformedGitOutput(format!(
                "phase diff repeated anchor {anchor}"
            )));
        };
        if !paths.is_empty() {
            return Err(DriftFingerprintError::MalformedGitOutput(format!(
                "phase diff repeated anchor {anchor}"
            )));
        }
        while index < fields.len() {
            let field = fields[index];
            if std::str::from_utf8(field)
                .ok()
                .and_then(|field| field.parse::<GitObjectId>().ok())
                .is_some_and(|next_anchor| anchor_set.contains(&next_anchor))
            {
                break;
            }
            let path = parse_phase_name_status_path(&fields, &mut index)?;
            paths.push(parse_path(path)?);
        }
        ordering::normalize_paths(paths);
    }
    Ok(paths_by_anchor)
}

/// Consume one ordinary or combined name-status entry and return its path bytes.
fn parse_phase_name_status_path<'output>(
    fields: &[&'output [u8]],
    index: &mut usize,
) -> Result<&'output [u8], DriftFingerprintError> {
    let status_field = fields[*index];
    *index += 1;
    let tab_position = status_field.iter().position(|byte| *byte == b'\t');
    let (status, inline_path) = tab_position.map_or((status_field, None), |position| {
        (
            &status_field[..position],
            Some(&status_field[position + 1..]),
        )
    });
    if status.is_empty()
        || !status.iter().all(|byte| {
            matches!(
                byte,
                b'A' | b'C' | b'D' | b'M' | b'R' | b'T' | b'U' | b'X' | b'B'
            )
        })
    {
        return Err(DriftFingerprintError::MalformedGitOutput(
            "phase name-status output contained an invalid status".to_owned(),
        ));
    }
    if let Some(path) = inline_path {
        return Ok(path);
    }
    let Some(path) = fields.get(*index) else {
        return Err(DriftFingerprintError::MalformedGitOutput(
            "phase name-status output ended before its path".to_owned(),
        ));
    };
    *index += 1;
    Ok(path)
}

pub(super) fn parse_working_tree_status(
    bytes: &[u8],
) -> Result<WorkingTreeChangePartition, DriftFingerprintError> {
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    let mut untracked = Vec::new();
    visit_working_tree_status(bytes, |status, path| {
        let path = parse_path(path)?;
        match status {
            b"??" => untracked.push(path),
            b"!!" => {},
            [index_status, worktree_status] => {
                if *index_status != b' ' {
                    staged.push(path.clone());
                }
                if *worktree_status != b' ' {
                    unstaged.push(path);
                }
            },
        }
        Ok(())
    })?;
    ordering::normalize_paths(&mut staged);
    ordering::normalize_paths(&mut unstaged);
    ordering::normalize_paths(&mut untracked);
    Ok(WorkingTreeChangePartition {
        staged,
        unstaged,
        untracked,
    })
}

/// Read changed path bytes so scope checks can include paths outside UTF-8.
pub(crate) fn unparsed_working_tree_changed_paths(bytes: &[u8]) -> Result<Vec<Vec<u8>>, GitError> {
    let mut paths = Vec::new();
    visit_working_tree_status(bytes, |status, path| {
        if !matches!(status, b"!!" | b"  ") {
            paths.push(path.to_vec());
        }
        Ok(())
    })
    .map_err(|error| GitError::RepositoryReadFailed {
        activity:   "read working tree status paths",
        diagnostic: error.to_string(),
    })?;
    Ok(paths)
}

fn visit_working_tree_status<'status>(
    bytes: &'status [u8],
    mut visit: impl FnMut(&[u8; 2], &'status [u8]) -> Result<(), DriftFingerprintError>,
) -> Result<(), DriftFingerprintError> {
    let mut fields = bytes
        .split(|byte| *byte == b'\0')
        .filter(|field| !field.is_empty());
    while let Some(record) = fields.next() {
        let [index_status, worktree_status, b' ', _, ..] = record else {
            return Err(DriftFingerprintError::MalformedGitOutput(
                "porcelain status record did not contain XY and a path".to_owned(),
            ));
        };
        let status = [*index_status, *worktree_status];
        visit(&status, &record[3..])?;
        if status.iter().any(|column| matches!(column, b'R' | b'C')) {
            let Some(previous_path) = fields.next() else {
                return Err(DriftFingerprintError::MalformedGitOutput(
                    "porcelain rename or copy ended before its second path".to_owned(),
                ));
            };
            visit(&status, previous_path)?;
        }
    }
    Ok(())
}

fn nul_fields(bytes: &[u8]) -> Vec<&[u8]> {
    bytes
        .split(|byte| *byte == b'\0')
        .filter(|field| !field.is_empty())
        .collect()
}

fn parse_path(bytes: &[u8]) -> Result<ReservationScopePath, DriftFingerprintError> {
    let path = std::str::from_utf8(bytes)
        .map_err(|error| DriftFingerprintError::NonUtf8Path(error.to_string()))?;
    ReservationScopePath::from_str(path)
        .map_err(|error| DriftFingerprintError::InvalidPath(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::ErrorKind;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;
    use std::process::Output;

    use super::DriftFingerprintError;
    use super::IncursionAttributionAnchorState;
    use super::completed_git_output;
    use super::parse_incursion_path_log;
    use super::parse_phase_committed_paths;
    use super::parse_working_tree_status;
    use crate::git::GitCommandOutputAvailability;
    use crate::git::GitError;
    use crate::git::INCURSION_ATTRIBUTION_RECORD_MARKER;
    use crate::git::Reachability;
    use crate::ids::GitObjectId;

    const COMMIT_OBJECT_ID: &str = "0000000000000000000000000000000000000000";
    const SECOND_COMMIT_OBJECT_ID: &str = "1111111111111111111111111111111111111111";

    #[test]
    fn phase_diff_parser_keeps_empty_and_pathological_anchor_results_distinct()
    -> Result<(), Box<dyn std::error::Error>> {
        let first = COMMIT_OBJECT_ID.parse::<GitObjectId>()?;
        let second = SECOND_COMMIT_OBJECT_ID.parse::<GitObjectId>()?;
        let output = format!("{COMMIT_OBJECT_ID}\0M\0tab\tname\0A\0line\nname\0M\0café.rs\0");

        let parsed =
            parse_phase_committed_paths(output.as_bytes(), &[first.clone(), second.clone()])?;
        let path_names = parsed
            .into_iter()
            .map(|(anchor, paths)| {
                (
                    anchor,
                    paths.into_iter().map(|path| path.to_string()).collect(),
                )
            })
            .collect::<HashMap<_, Vec<String>>>();

        assert_eq!(
            path_names.get(&first),
            Some(&vec![
                "café.rs".to_owned(),
                "line\nname".to_owned(),
                "tab\tname".to_owned(),
            ])
        );
        assert_eq!(path_names.get(&second), Some(&Vec::new()));
        Ok(())
    }

    #[test]
    fn phase_diff_parser_accepts_dense_combined_name_status()
    -> Result<(), Box<dyn std::error::Error>> {
        let anchor = COMMIT_OBJECT_ID.parse::<GitObjectId>()?;
        let output = format!("{COMMIT_OBJECT_ID}\0MM\0merge-changed.txt\0");

        let parsed = parse_phase_committed_paths(output.as_bytes(), std::slice::from_ref(&anchor))?;
        let path_names = parsed[&anchor]
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();

        assert_eq!(path_names, ["merge-changed.txt"]);
        Ok(())
    }

    #[test]
    fn porcelain_parser_consumes_second_path_for_combined_rename_and_copy_statuses()
    -> Result<(), Box<dyn std::error::Error>> {
        let working_tree_change_partition = parse_working_tree_status(
            b"RM renamed.txt\0original.txt\0CM copied.txt\0source.txt\0?? untracked.txt\0",
        )?;
        let tracked_path_names = working_tree_change_partition
            .tracked()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();

        assert_eq!(
            tracked_path_names,
            vec!["copied.txt", "original.txt", "renamed.txt", "source.txt"]
        );
        assert_eq!(
            working_tree_change_partition
                .untracked
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["untracked.txt"]
        );
        Ok(())
    }

    #[test]
    fn incursion_log_parser_preserves_literal_and_non_ascii_path_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        let path_names = [
            ":leading.txt",
            "star*[name].txt",
            "tab\tname.txt",
            "line\nname.txt",
            "café.txt",
        ];
        let mut output = Vec::new();
        output.push(0);
        output.extend_from_slice(INCURSION_ATTRIBUTION_RECORD_MARKER.as_bytes());
        output.push(0);
        output.extend_from_slice(COMMIT_OBJECT_ID.as_bytes());
        output.push(0);
        output.extend_from_slice(b"1700000000");
        output.push(0);
        output.extend_from_slice(b"literal paths");
        output.push(0);
        output.push(0);
        for (index, path) in path_names.iter().enumerate() {
            if index > 0 {
                output.push(0);
            }
            output.extend_from_slice(path.as_bytes());
        }
        output.push(0);

        let commits = parse_incursion_path_log(&output)?;
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].commit.to_string(), COMMIT_OBJECT_ID);
        assert_eq!(commits[0].committed_at, "1700000000".parse()?);
        assert_eq!(commits[0].subject, "literal paths");
        assert_eq!(
            commits[0]
                .paths
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            path_names
        );
        Ok(())
    }

    #[test]
    fn anchor_reachability_maps_to_three_attribution_states() {
        assert_eq!(
            IncursionAttributionAnchorState::from(Reachability::Ancestor),
            IncursionAttributionAnchorState::UsableAncestor
        );
        assert_eq!(
            IncursionAttributionAnchorState::from(Reachability::ObjectUnknown),
            IncursionAttributionAnchorState::ObjectUnknown
        );
        assert_eq!(
            IncursionAttributionAnchorState::from(Reachability::NotAncestor),
            IncursionAttributionAnchorState::NotAncestorOfHead
        );
    }

    #[test]
    fn drift_command_failure_bounds_git_stderr_at_a_character_boundary() {
        let prefix = "a".repeat(1004);
        let stderr = format!("{prefix}雪{}", "tail".repeat(12));
        let from_git = DriftFingerprintError::query_at(
            "read commit history",
            std::path::Path::new("/repo"),
        )(GitError::CommandFailed {
            command: "log",
            stderr:  stderr.clone(),
        });
        let direct = completed_git_output(
            GitCommandOutputAvailability::Available(Output {
                status: ExitStatus::from_raw(1 << 8),
                stdout: Vec::new(),
                stderr: stderr.into_bytes(),
            }),
            &["log"],
        );
        let expected = format!("git log failed while computing drift: {prefix} [stderr truncated]");
        assert_eq!(
            from_git.to_string(),
            format!("git log at /repo failed while computing drift: {prefix} [stderr truncated]")
        );
        let error = DriftFingerprintError::query_at(
            "read commit history",
            std::path::Path::new("/repo"),
        )(GitError::MissingCommitExpression {
            expression: "HEAD".into(),
        });
        assert_eq!(
            error.to_string(),
            "Cannot read commit history for drift at /repo: git commit expression \"HEAD\" does not resolve"
        );
        let status = DriftFingerprintError::query_at(
            "read worktree changes",
            std::path::Path::new("/repo"),
        )(GitError::Io(std::io::Error::other("denied")));
        assert_eq!(
            status.to_string(),
            "Cannot read worktree changes for drift at /repo: denied"
        );
        assert_eq!(
            direct.as_ref().err().map(ToString::to_string),
            Some(expected)
        );
    }

    #[test]
    fn drift_spawn_error_names_the_git_command_and_directory() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let directory = root.path().join("absent");
        let arguments = ["log", "HEAD"];
        let execution = crate::git::execute_read_only_git(&directory, &arguments);
        let result = completed_git_output(execution, &arguments);
        let cause = std::fs::metadata(&directory)
            .err()
            .ok_or_else(|| std::io::Error::other("expected an absent directory"))?;
        assert_eq!(
            result.err().map(|error| error.to_string()),
            Some(format!(
                "Cannot compute drift. Cannot run git log at {}: {cause}",
                directory.display()
            ))
        );
        Ok(())
    }

    #[test]
    fn unavailable_and_unsuccessful_git_executions_remain_distinct() {
        let unavailable = completed_git_output(
            GitCommandOutputAvailability::Unavailable(std::io::Error::new(
                ErrorKind::NotFound,
                "git missing",
            )),
            &["log"],
        );
        assert!(matches!(unavailable, Err(DriftFingerprintError::Io(_))));

        let unsuccessful = completed_git_output(
            GitCommandOutputAvailability::Available(Output {
                status: ExitStatus::from_raw(1 << 8),
                stdout: Vec::new(),
                stderr: b"rejected".to_vec(),
            }),
            &["log"],
        );
        assert!(matches!(
            unsuccessful,
            Err(DriftFingerprintError::CommandFailed { .. })
        ));
    }
}
