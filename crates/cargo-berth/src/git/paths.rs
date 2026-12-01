//! Which paths a batch of commits touched.
//!
//! These reads answer a different question from reachability: not whether one
//! commit contains another, but which files a range of commits changed. Both
//! members return git's output raw — the arguments supplied and the process
//! result — for `drift/git_output.rs` to parse into attribution records.

use std::collections::HashSet;
use std::fmt::Write;
use std::path::Path;

use super::command;
use super::command::GitCommandOutputAvailability;
use super::constants::GIT_DENSE_COMBINED_ARG;
use super::constants::GIT_DIFF_TREE_COMMAND;
use super::constants::GIT_EXCLUDE_REVISION_PREFIX;
use super::constants::GIT_FIRST_PARENT_ARG;
use super::constants::GIT_FIRST_PARENT_MERGE_DIFF_ARG;
use super::constants::GIT_LITERAL_TOP_PATHSPEC_PREFIX;
use super::constants::GIT_LOG_COMMAND;
use super::constants::GIT_MAX_COUNT_ARG_PREFIX;
use super::constants::GIT_MERGE_BASE_COMMAND;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NAME_STATUS_ARG;
use super::constants::GIT_NO_COMMIT_FORMAT_ARG;
use super::constants::GIT_NO_MERGE_BASE_EXIT_CODE;
use super::constants::GIT_NO_RENAMES_ARG;
use super::constants::GIT_NUL_TERMINATED_ARG;
use super::constants::GIT_PARENTS_ARG;
use super::constants::GIT_PATHSPEC_SEPARATOR;
use super::constants::GIT_RANGE_COMMIT_RECORD_MARKER;
use super::constants::GIT_RECURSIVE_ARG;
use super::constants::GIT_REV_LIST_COMMAND;
use super::constants::GIT_REVERSE_ARG;
use super::constants::GIT_ROOT_ARG;
use super::constants::GIT_STDIN_ARG;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;

/// Check every changed path in the candidate range, including changes a later commit reverts.
pub(crate) fn commit_range_touches_only(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    owns_path: impl Fn(&[u8]) -> bool,
) -> bool {
    let range = format!("{start}..{end}");
    let arguments = [
        GIT_LOG_COMMAND,
        GIT_NO_COMMIT_FORMAT_ARG,
        GIT_NAME_ONLY_ARG,
        GIT_NUL_TERMINATED_ARG,
        GIT_NO_RENAMES_ARG,
        GIT_FIRST_PARENT_MERGE_DIFF_ARG,
        &range,
        GIT_PATHSPEC_SEPARATOR,
    ];
    command::git_output(repository_root, arguments).is_ok_and(|output| {
        output.status.success()
            && output
                .stdout
                .strip_suffix(&[0])
                .is_some_and(|paths| paths.split(|byte| *byte == 0).all(owns_path))
    })
}

/// One first-parent commit of a range and the paths it changed against its first parent.
pub(crate) struct CommitPaths {
    /// The parent that the range walk follows.
    pub(crate) first_parent: GitObjectId,
    /// The repository paths the commit changed.
    pub(crate) paths:        Vec<Vec<u8>>,
}

/// Read each first-parent commit after `start` through `end`, oldest first, with its paths.
///
/// A commit that `target` reaches is not listed: a fast-forward to the target brought it, so it
/// is not phase work.
pub(crate) fn first_parent_commit_paths(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    target: &GitObjectId,
) -> Option<Vec<CommitPaths>> {
    let range = format!("{start}..{end}");
    let excluded_target = format!("{GIT_EXCLUDE_REVISION_PREFIX}{target}");
    let record_format = format!("--format=%x00{GIT_RANGE_COMMIT_RECORD_MARKER}%x00%P");
    let arguments = [
        GIT_LOG_COMMAND,
        GIT_FIRST_PARENT_ARG,
        GIT_REVERSE_ARG,
        &record_format,
        GIT_NAME_ONLY_ARG,
        GIT_NUL_TERMINATED_ARG,
        GIT_NO_RENAMES_ARG,
        GIT_FIRST_PARENT_MERGE_DIFF_ARG,
        &range,
        &excluded_target,
        GIT_PATHSPEC_SEPARATOR,
    ];
    let output = command::git_output(repository_root, arguments).ok()?;
    if !output.status.success() {
        return None;
    }
    parse_commit_paths(&output.stdout)
}

/// Parse the range log into commits, each with its first parent.
fn parse_commit_paths(bytes: &[u8]) -> Option<Vec<CommitPaths>> {
    marked_log_records::<1>(bytes, GIT_RANGE_COMMIT_RECORD_MARKER)
        .ok()?
        .into_iter()
        .map(|record| {
            let [parents] = record.fields;
            let first_parent = std::str::from_utf8(parents)
                .ok()?
                .split_ascii_whitespace()
                .next()?
                .parse()
                .ok()?;
            let paths = record.paths.into_iter().map(<[u8]>::to_vec).collect();
            Some(CommitPaths {
                first_parent,
                paths,
            })
        })
        .collect()
}

/// One record of a `git log -z --name-only` output whose format starts with a marker.
pub(crate) struct MarkedLogRecord<'bytes, const FIELDS: usize> {
    /// The format fields after the marker, in order.
    pub(crate) fields: [&'bytes [u8]; FIELDS],
    /// The paths after the format fields.
    pub(crate) paths:  Vec<&'bytes [u8]>,
}

/// A marked log output that does not have the record shape.
pub(crate) enum MarkedLogError {
    /// A record does not start with the marker.
    MissingMarker,
    /// The output ends before the format field at `index`.
    MissingField { index: usize },
}

/// Split `<NUL><marker><NUL><field>…<NUL><LF><path><NUL>…` output into records.
///
/// An empty field ends the paths of a record when the output ends or the marker follows it.
pub(crate) fn marked_log_records<'bytes, const FIELDS: usize>(
    bytes: &'bytes [u8],
    marker: &str,
) -> Result<Vec<MarkedLogRecord<'bytes, FIELDS>>, MarkedLogError> {
    let mut fields = bytes.split(|byte| *byte == 0).peekable();
    let mut records = Vec::new();
    while let Some(field) = fields.next() {
        if field.is_empty() {
            continue;
        }
        if field != marker.as_bytes() {
            return Err(MarkedLogError::MissingMarker);
        }
        let mut header = [&[][..]; FIELDS];
        for (index, slot) in header.iter_mut().enumerate() {
            *slot = fields
                .next()
                .ok_or(MarkedLogError::MissingField { index })?;
        }
        let mut paths = Vec::new();
        loop {
            if let Some(path) = fields.next_if(|field| !field.is_empty()) {
                let path = if paths.is_empty() {
                    path.strip_prefix(b"\n").unwrap_or(path)
                } else {
                    path
                };
                paths.push(path);
                continue;
            }
            if fields.next().is_none()
                || fields.peek().is_none_or(|next| *next == marker.as_bytes())
            {
                break;
            }
        }
        records.push(MarkedLogRecord {
            fields: header,
            paths,
        });
    }
    Ok(records)
}

/// Prove that two tips share no commits beyond the excluded histories.
pub(crate) fn commit_ranges_are_disjoint(
    repository_root: &Path,
    left: &GitObjectId,
    right: &GitObjectId,
    excluded: &[&GitObjectId],
) -> bool {
    let Ok(bases) = command::git_output(
        repository_root,
        [
            GIT_MERGE_BASE_COMMAND,
            "--all",
            &left.to_string(),
            &right.to_string(),
        ],
    ) else {
        return false;
    };
    if bases.status.code() == Some(GIT_NO_MERGE_BASE_EXIT_CODE) {
        return true;
    }
    let Ok(bases_text) = std::str::from_utf8(&bases.stdout) else {
        return false;
    };
    if !bases.status.success() || bases_text.is_empty() {
        return false;
    }
    every_commit_reached(repository_root, bases_text.lines(), excluded)
}

/// Whether one of `excluded` reaches each of `commits`.
fn every_commit_reached<'commit>(
    repository_root: &Path,
    commits: impl IntoIterator<Item = &'commit str>,
    excluded: &[&GitObjectId],
) -> bool {
    let mut arguments = vec![
        GIT_REV_LIST_COMMAND.to_owned(),
        format!("{GIT_MAX_COUNT_ARG_PREFIX}1"),
    ];
    arguments.extend(commits.into_iter().map(str::to_owned));
    arguments.extend(
        excluded
            .iter()
            .map(|commit| format!("{GIT_EXCLUDE_REVISION_PREFIX}{commit}")),
    );
    command::git_output_dynamic(repository_root, &arguments)
        .is_ok_and(|output| output.status.success() && output.stdout.is_empty())
}

/// Prove that a foreign checkout obtained a linear candidate only through merge parents.
///
/// The candidate is linear along its first parents. A candidate merge's other parents must be
/// on `target`: a merge of the target into the phase brings no foreign work.
pub(crate) fn checkout_imported_linear_candidate(
    repository_root: &Path,
    candidate_start: &GitObjectId,
    candidate: &GitObjectId,
    foreign_tip: &GitObjectId,
    target: &GitObjectId,
    excluded: &[&GitObjectId],
) -> bool {
    let candidate_revision = candidate.to_string();
    let candidate_start_revision = candidate_start.to_string();
    let Some(candidate_history) = revision_parents(
        repository_root,
        candidate,
        &[candidate_start],
        ParentWalk::First,
    ) else {
        return false;
    };
    let mut candidate_commits = HashSet::new();
    let mut merged_parents = Vec::new();
    let mut next = candidate_revision.as_str();
    for line in candidate_history.lines() {
        let mut fields = line.split_ascii_whitespace();
        let (Some(commit), Some(parent)) = (fields.next(), fields.next()) else {
            return false;
        };
        if commit != next {
            return false;
        }
        candidate_commits.insert(commit);
        merged_parents.extend(fields);
        next = parent;
    }
    if next != candidate_start_revision
        || candidate_commits.contains(foreign_tip.to_string().as_str())
        || !merged_parents.is_empty()
            && !every_commit_reached(repository_root, merged_parents, &[target])
    {
        return false;
    }

    let mut boundaries = vec![candidate];
    boundaries.extend_from_slice(excluded);
    let Some(foreign_history) =
        revision_parents(repository_root, foreign_tip, &boundaries, ParentWalk::Every)
    else {
        return false;
    };
    let mut import_edges = 0;
    for line in foreign_history.lines() {
        let mut parents = line.split_ascii_whitespace().skip(1);
        if parents
            .next()
            .is_some_and(|parent| candidate_commits.contains(parent))
        {
            return false;
        }
        import_edges += parents
            .filter(|parent| candidate_commits.contains(parent))
            .count();
    }
    import_edges != 0
}

/// Which commits a parent listing walks.
#[derive(Clone, Copy)]
enum ParentWalk {
    /// Every commit reached from the tip.
    Every,
    /// Only the first-parent chain of the tip.
    First,
}

/// List each walked commit from `tip` back to `excluded`, with all of its parents.
fn revision_parents(
    repository_root: &Path,
    tip: &GitObjectId,
    excluded: &[&GitObjectId],
    walk: ParentWalk,
) -> Option<String> {
    let mut arguments = vec![GIT_REV_LIST_COMMAND.to_owned()];
    if matches!(walk, ParentWalk::First) {
        arguments.push(GIT_FIRST_PARENT_ARG.to_owned());
    }
    arguments.extend([GIT_PARENTS_ARG.to_owned(), tip.to_string()]);
    arguments.extend(
        excluded
            .iter()
            .map(|commit| format!("{GIT_EXCLUDE_REVISION_PREFIX}{commit}")),
    );
    let output = command::git_output_dynamic(repository_root, &arguments).ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// Compare every readable phase start with one target, and read what the target itself
/// introduced, in a single git invocation.
///
/// `diff-tree --stdin` prefixes every non-empty result with the first supplied
/// object, so each pair line starts with its distinct phase-start anchor and the
/// lone target line starts with the target. Empty comparisons emit no record and
/// remain distinguishable because callers initialize every requested anchor before
/// parsing the output.
///
/// An anchor already standing at the target is dropped rather than compared with
/// itself: that comparison is empty by construction, and asking it would key two
/// different questions to one object. The record under the target is always the
/// target's own diff, so a caller that anchors there supplies the empty range itself.
pub(crate) fn phase_committed_path_diffs(
    repository_root: &Path,
    anchors: &[GitObjectId],
    target: &GitObjectId,
) -> GitCommandOutputAvailability {
    let mut input = anchors.iter().filter(|anchor| *anchor != target).fold(
        String::new(),
        |mut input, anchor| {
            let _ = writeln!(input, "{anchor} {target}");
            input
        },
    );
    let _ = writeln!(input, "{target}");
    let arguments = [
        GIT_DIFF_TREE_COMMAND.to_owned(),
        GIT_STDIN_ARG.to_owned(),
        GIT_RECURSIVE_ARG.to_owned(),
        GIT_NAME_STATUS_ARG.to_owned(),
        GIT_NUL_TERMINATED_ARG.to_owned(),
        GIT_NO_RENAMES_ARG.to_owned(),
        GIT_DENSE_COMBINED_ARG.to_owned(),
        GIT_ROOT_ARG.to_owned(),
    ];
    command::git_output_dynamic_with_input(repository_root, &arguments, input.as_bytes()).into()
}

/// Read every selected path's commits for later per-anchor membership filtering.
///
/// Each record carries the commit, its committer time in whole seconds, and its subject,
/// then the selected paths it touched.
pub(crate) fn incursion_path_log(
    repository_root: &Path,
    target: &GitObjectId,
    reservation_scope_paths: &[ReservationScopePath],
) -> IncursionPathLogInvocation {
    let record_format =
        format!("--format=%x00{INCURSION_ATTRIBUTION_RECORD_MARKER}%x00%H%x00%ct%x00%s");
    let mut arguments = Vec::with_capacity(reservation_scope_paths.len() + 8);
    arguments.extend([
        GIT_LOG_COMMAND.to_owned(),
        GIT_NUL_TERMINATED_ARG.to_owned(),
        GIT_NAME_ONLY_ARG.to_owned(),
        GIT_NO_RENAMES_ARG.to_owned(),
        GIT_DENSE_COMBINED_ARG.to_owned(),
        record_format,
        target.to_string(),
        GIT_PATHSPEC_SEPARATOR.to_owned(),
    ]);
    arguments.extend(
        reservation_scope_paths
            .iter()
            .map(|path| format!("{GIT_LITERAL_TOP_PATHSPEC_PREFIX}{path}")),
    );
    let git_command_output_availability =
        command::git_output_dynamic(repository_root, &arguments).into();
    IncursionPathLogInvocation {
        arguments,
        output_availability: git_command_output_availability,
    }
}

/// The record boundary emitted by the batched incursion-attribution log.
pub(crate) const INCURSION_ATTRIBUTION_RECORD_MARKER: &str = "cargo-berth-incursion-commit";

/// One incursion path-log invocation and the exact arguments supplied to git.
pub(crate) struct IncursionPathLogInvocation {
    /// The arguments supplied after the git binary.
    pub(crate) arguments:           Vec<String>,
    /// Whether that invocation left a process output available.
    pub(crate) output_availability: GitCommandOutputAvailability,
}
