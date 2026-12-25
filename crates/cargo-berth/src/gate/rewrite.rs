//! Branch rewrites and the phase-anchor re-anchoring one forces.

const RESOLVE_REWRITE_ADMINISTRATIVE_DIRECTORY: &str =
    "resolve the rewrite administrative directory";

const NON_UTF8_REWRITE_PATH: &str = "path is not UTF-8";
const ENCODE_REWRITE_ADMINISTRATIVE_DIRECTORY: &str = "encode the rewrite administrative directory";

use std::collections::HashSet;
use std::convert::Infallible;
use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;

use super::RewriteCreatedCommits;
use super::error::GateError;
use super::error::GateTransactionRejection;
use super::map_phase_interval;
use super::permit;
use super::reference_transaction::ReferenceObject;
use super::reference_transaction::ReferenceUpdate;
use super::rewrite_map::PhaseRewriteMapping;
use super::rewrite_map::RewriteMapPair;
use crate::git;
use crate::git::GIT_IGNORE_MISSING_ARG;
use crate::git::GitError;
use crate::git::GitOutputSource;
use crate::git::GitReply;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::git::ScopedPatchComparison;
use crate::git::ScopedPatchTargetHistory;
use crate::ids::CoordinationRunId;
use crate::ids::GitObjectId;
use crate::ledger;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::FullRefName;
use crate::ledger::JournalOperation;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerError;
use crate::ledger::LedgerReconciliationOutcome;
use crate::ledger::ReconciliationValidation;
use crate::ledger::ReservationSnapshot;
use crate::ledger::WorktreeContext;
use crate::reconcile::GateReconciliationError;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;

/// One branch whose new tip no longer contains the tip it replaced.
#[derive(Clone)]
pub(super) struct BranchRewrite {
    /// The full `refs/heads/...` name the transaction moved.
    reference: FullRefName,
    /// The tip the branch carried before the rewrite.
    previous:  GitObjectId,
    /// The tip the branch carries now.
    proposed:  GitObjectId,
}

/// Select the branch updates that discarded history rather than extending it.
///
/// A rebase, an amend, and a reset all land here; an ordinary commit and a fast-forward
/// merge do not, because their previous tip survives in the proposed history.
/// Call only for committed transactions, when the branch reflog contains this update.
pub(super) fn branch_rewrites(
    issuing_directory: &Path,
    updates: &[&ReferenceUpdate],
) -> Result<Vec<BranchRewrite>, GateError> {
    let mut rewrites = Vec::new();
    for update in updates {
        let ReferenceObject::Object(proposed) = &update.proposed else {
            continue;
        };
        let previous = match &update.previous {
            ReferenceObject::Object(previous) => previous.clone(),
            ReferenceObject::Absent => {
                match apply_rebase_previous_tip(issuing_directory, &update.reference, proposed)? {
                    ApplyRebasePreviousTip::Verified(previous) => previous,
                    ApplyRebasePreviousTip::NotApplyBranch => continue,
                }
            },
            ReferenceObject::Symbolic(_) => continue,
        };
        if &previous == proposed {
            continue;
        }
        match git::reachability(issuing_directory, &previous, proposed).map_err(GateError::Git)? {
            Reachability::NotAncestor => rewrites.push(BranchRewrite {
                reference: update.reference.clone(),
                previous,
                proposed: proposed.clone(),
            }),
            Reachability::Ancestor | Reachability::ObjectUnknown => {},
        }
    }
    Ok(rewrites)
}

/// Whether an apply rebase establishes the branch's replaced history.
enum ApplyRebasePreviousTip {
    /// No apply map exists, or a stopped rebase does not update this branch.
    NotApplyBranch,
    /// Rebase metadata or the uninterrupted branch reflog supplies the previous tip.
    Verified(GitObjectId),
}

/// Recover an apply rebase's omitted previous tip and verify every old map commit.
fn apply_rebase_previous_tip(
    issuing_directory: &Path,
    reference: &FullRefName,
    proposed: &GitObjectId,
) -> Result<ApplyRebasePreviousTip, GateError> {
    let context = WorktreeContext::discover(issuing_directory)?;
    let directory = context.administrative_directory().join("rebase-apply");
    let rewrite_map = directory.join("rewritten");
    let contents = match fs::read_to_string(&rewrite_map) {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(ApplyRebasePreviousTip::NotApplyBranch);
        },
        Err(error) => {
            return Err(LedgerError::io("read the apply rebase map", &rewrite_map, error).into());
        },
    };
    let onto_path = directory.join("onto");
    let previous = if onto_path.try_exists().map_err(LedgerError::io_at(
        "check for the apply rebase base",
        &onto_path,
    ))? {
        match stopped_apply_rebase_previous_tip(&directory, reference)? {
            ApplyRebasePreviousTip::Verified(previous) => previous,
            ApplyRebasePreviousTip::NotApplyBranch => {
                return Ok(ApplyRebasePreviousTip::NotApplyBranch);
            },
        }
    } else {
        uninterrupted_apply_rebase_previous_tip(context.repository_root(), reference, proposed)?
    };
    let pairs = decode_rewrite_map(&contents).map_err(LedgerError::io_at(
        "decode the apply rebase map",
        &rewrite_map,
    ))?;
    for pair in pairs {
        if git::reachability(context.repository_root(), &pair.old, &previous)
            .map_err(GateError::Git)?
            != Reachability::Ancestor
        {
            return Err(LedgerError::io(
                "verify the apply rebase map against the previous tip",
                &rewrite_map,
                io::Error::new(
                    ErrorKind::InvalidData,
                    "the previous tip does not contain every old map commit",
                ),
            )
            .into());
        }
    }
    Ok(ApplyRebasePreviousTip::Verified(previous))
}

/// A stopped apply rebase records its original tip independently of branch reflog gaps.
fn stopped_apply_rebase_previous_tip(
    directory: &Path,
    reference: &FullRefName,
) -> Result<ApplyRebasePreviousTip, LedgerError> {
    let head_name_path = directory.join("head-name");
    let head_name = fs::read_to_string(&head_name_path).map_err(LedgerError::io_at(
        "read the stopped apply rebase branch",
        &head_name_path,
    ))?;
    // `head_name.trim_end_matches` strips only the line ending, as Git does; a valid ref name may
    // end in Unicode whitespace.
    let head_name = head_name.trim_end_matches(['\n', '\r']);
    // `head_name == "detached HEAD"` identifies a detached rebase, which never updates a branch.
    if head_name == "detached HEAD" {
        return Ok(ApplyRebasePreviousTip::NotApplyBranch);
    }
    if !head_name.starts_with("refs/heads/") {
        return Err(LedgerError::io(
            "verify the stopped apply rebase branch",
            &head_name_path,
            io::Error::new(
                ErrorKind::InvalidData,
                "the rebase does not name a local branch",
            ),
        ));
    }
    let rebase_full_ref_name: FullRefName = head_name.parse().map_err(|error| {
        LedgerError::io(
            "parse the stopped apply rebase branch",
            &head_name_path,
            io::Error::other(error),
        )
    })?;
    if &rebase_full_ref_name != reference {
        return Ok(ApplyRebasePreviousTip::NotApplyBranch);
    }
    let original_tip_path = directory.join("orig-head");
    let previous = fs::read_to_string(&original_tip_path)
        .map_err(LedgerError::io_at(
            "read the stopped apply rebase original tip",
            &original_tip_path,
        ))?
        .trim()
        .parse()
        .map_err(|error| {
            LedgerError::io(
                "parse the stopped apply rebase original tip",
                &original_tip_path,
                io::Error::other(error),
            )
        })?;
    Ok(ApplyRebasePreviousTip::Verified(previous))
}

/// Recover an uninterrupted apply rebase's omitted previous tip from its branch reflog.
///
/// Without `onto`, `RecordedDestinations` keeps only map destinations that this rebase
/// just created. No older reflog value can reach them, so a reflog gap cannot exclude
/// a created commit. User commands cannot run in this worktree before the rebase stops.
fn uninterrupted_apply_rebase_previous_tip(
    repository_root: &Path,
    reference: &FullRefName,
    proposed: &GitObjectId,
) -> Result<GitObjectId, GateError> {
    let current_git_object_id =
        branch_reflog_tip(repository_root, reference, 0).map_err(GateError::Git)?;
    if &current_git_object_id != proposed {
        return Err(LedgerError::io(
            "verify the apply rebase branch reflog",
            repository_root,
            io::Error::new(
                ErrorKind::InvalidData,
                format!("the reflog for {reference} does not end at proposed tip {proposed}"),
            ),
        )
        .into());
    }
    branch_reflog_tip(repository_root, reference, 1).map_err(GateError::Git)
}

/// Read one branch reflog entry through Git for either reference storage backend.
fn branch_reflog_tip(
    repository_root: &Path,
    reference: &FullRefName,
    entry: usize,
) -> Result<GitObjectId, GitError> {
    let reply = git::query(
        repository_root,
        ["rev-parse", "--verify", &format!("{reference}@{{{entry}}}")],
    )?
    .success()?;
    let source = GitOutputSource::Child(&reply.source);
    source.object_id(source.text(reply.output.stdout)?.trim())
}

/// One branch's immutable rewrite facts, shared by marker persistence and active re-anchoring.
pub(super) struct BranchRewriteEvent {
    /// The branch move whose pre-transaction history bounds this event.
    branch:          BranchRewrite,
    /// Only pairs whose destinations belong to this branch's introduced history.
    pairs:           Vec<RewriteMapPair>,
    /// Introduced commits observed before reconciliation can move retention refs.
    created_commits: Vec<GitObjectId>,
}

/// The boundary that identifies commits introduced by a rewrite operation.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum RewriteBase {
    /// The rebase backend recorded this history boundary beside its commit map.
    RebaseOnto(GitObjectId),
    /// An uninterrupted apply rebase records every created commit as a map destination.
    RecordedDestinations,
    /// An amend or reset has only the replaced tip and nominated pairs as boundaries.
    TipReplacement,
}

/// One rewrite operation's commit nominations and introduced-history boundary.
struct RewriteOperation {
    /// The operation's rule for bounding introduced history, independent of ref moves.
    base:  RewriteBase,
    /// Every nomination supplied by the operation, before filtering for each branch.
    pairs: Vec<RewriteMapPair>,
}

/// Copy each branch's rewrite facts using the issuing operation's history boundaries.
pub(super) fn capture_branch_rewrites(
    issuing_directory: &Path,
    rewrites: &[BranchRewrite],
) -> Result<Vec<BranchRewriteEvent>, GateError> {
    if rewrites.is_empty() {
        return Ok(Vec::new());
    }
    let context = WorktreeContext::discover(issuing_directory)?;
    let operation = read_rewrite_map(context.administrative_directory(), rewrites)?;
    let events = rewrites
        .iter()
        .map(|rewrite| {
            let created_commits = capture_rewrite_created_commits(
                context.repository_root(),
                context.administrative_directory(),
                &rewrite.proposed,
                &rewrite.previous,
                &operation.pairs,
                &operation.base,
            )
            .map_err(GateError::Git)?;
            let created = RewriteCreatedCommits::from_commits(created_commits.iter().cloned());
            Ok(BranchRewriteEvent {
                branch: rewrite.clone(),
                pairs: created.branch_pairs(&operation.pairs),
                created_commits,
            })
        })
        .collect::<Result<Vec<_>, GateError>>()?;
    for branch_rewrite_event in &events {
        permit::write_branch_rewrite_marker(
            context.common_git_directory(),
            context.administrative_directory(),
            branch_rewrite_event.pairs.clone(),
            vec![branch_rewrite_event.branch.proposed.clone()],
            branch_rewrite_event.created_commits.clone(),
        )?;
    }
    Ok(events)
}

/// Read the old protected phase commits in oldest-first topological order.
pub(crate) fn rewrite_phase_commits(
    repository_root: &Path,
    phase_start: &GitObjectId,
    protected_tip: &GitObjectId,
) -> Result<Vec<GitObjectId>, GitError> {
    read_rewrite_history(
        repository_root,
        &[
            "--reverse",
            "--topo-order",
            &format!("{phase_start}..{protected_tip}"),
        ],
    )
}

/// The answer of a history read to a start commit that Git removed.
#[derive(Clone, Copy)]
pub(crate) enum RemovedCommits {
    /// The read fails.
    Refused,
    /// The read continues with the other start commits.
    Omitted,
}

/// Read the commits that one of `commits` reaches and `phase_start` does not reach.
pub(crate) fn rewrite_commits_after(
    repository_root: &Path,
    commits: &[&GitObjectId],
    phase_start: &GitObjectId,
    removed: RemovedCommits,
) -> Result<Vec<GitObjectId>, GitError> {
    let mut revisions = match removed {
        RemovedCommits::Refused => Vec::new(),
        RemovedCommits::Omitted => vec![GIT_IGNORE_MISSING_ARG.to_owned()],
    };
    revisions.extend(commits.iter().copied().map(ToString::to_string));
    revisions.push(format!("^{phase_start}"));
    read_rewrite_history(
        repository_root,
        &revisions.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

/// Read a rewritten tip's complete first-parent history, including its root base.
pub(crate) fn rewritten_first_parent_history(
    repository_root: &Path,
    tip: &GitObjectId,
) -> Result<Vec<GitObjectId>, GitError> {
    read_rewrite_history(
        repository_root,
        &["--reverse", "--first-parent", &tip.to_string()],
    )
}

/// Capture a branch's introduced commits independently of all current ref values.
pub(crate) fn capture_rewrite_created_commits(
    repository_root: &Path,
    worktree_administrative_directory: &Path,
    new_tip: &GitObjectId,
    previous_tip: &GitObjectId,
    pairs: &[RewriteMapPair],
    base: &RewriteBase,
) -> Result<Vec<GitObjectId>, GitError> {
    // `directory` supplies an explicit absolute Git directory so Git recognizes the issuing
    // worktree; discovering Git from inside its administrative directory can count its HEAD
    // twice.
    let directory = fs::canonicalize(worktree_administrative_directory).map_err(|error| {
        GitError::file_io(
            RESOLVE_REWRITE_ADMINISTRATIVE_DIRECTORY,
            worktree_administrative_directory,
            error,
        )
    })?;
    let directory = directory.to_str().ok_or_else(|| {
        GitError::file_io(
            ENCODE_REWRITE_ADMINISTRATIVE_DIRECTORY,
            &directory,
            io::Error::new(ErrorKind::InvalidInput, NON_UTF8_REWRITE_PATH),
        )
    })?;
    let mut arguments = vec![
        format!("{}{directory}", crate::git::GIT_DIR_PREFIX),
        "rev-list".to_owned(),
        GIT_IGNORE_MISSING_ARG.to_owned(),
        new_tip.to_string(),
        "--not".to_owned(),
    ];
    if let RewriteBase::RebaseOnto(onto_git_object_id) = base {
        arguments.push(onto_git_object_id.to_string());
    }
    arguments.extend(
        pairs
            .iter()
            .map(|rewrite_map_pair| rewrite_map_pair.old.to_string()),
    );
    arguments.push(previous_tip.to_string());
    let mut created = decode_rewrite_history(git::query(repository_root, arguments)?)?;
    if *base == RewriteBase::RecordedDestinations {
        let destinations = pairs
            .iter()
            .map(|rewrite_map_pair| &rewrite_map_pair.new)
            .collect::<HashSet<_>>();
        created.retain(|git_object_id| destinations.contains(git_object_id));
    }
    Ok(created)
}

/// Decode a rewrite history query through the shared Git execution boundary.
fn read_rewrite_history(
    repository_root: &Path,
    revisions: &[&str],
) -> Result<Vec<GitObjectId>, GitError> {
    let arguments = [&["rev-list"], revisions].concat();
    decode_rewrite_history(git::query(repository_root, arguments)?)
}

fn decode_rewrite_history(reply: GitReply) -> Result<Vec<GitObjectId>, GitError> {
    let reply = reply.success()?;
    GitOutputSource::Child(&reply.source).commits(reply.output.stdout)
}

/// Read either rebase backend's map, or nominate tip replacement for an amend/reset.
fn read_rewrite_map(
    administrative_directory: &Path,
    rewrites: &[BranchRewrite],
) -> Result<RewriteOperation, LedgerError> {
    for (backend, map_name) in [
        ("rebase-merge", "rewritten-list"),
        ("rebase-apply", "rewritten"),
    ] {
        let directory = administrative_directory.join(backend);
        let map_path = directory.join(map_name);
        let contents = match fs::read_to_string(&map_path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(LedgerError::io("read the rebase map", &map_path, error)),
        };
        let onto_path = directory.join("onto");
        let base = match fs::read_to_string(&onto_path) {
            Ok(onto) => RewriteBase::RebaseOnto(onto.trim().parse().map_err(|error| {
                LedgerError::io("parse the rebase base", &onto_path, io::Error::other(error))
            })?),
            Err(error) if backend == "rebase-apply" && error.kind() == ErrorKind::NotFound => {
                RewriteBase::RecordedDestinations
            },
            Err(error) => return Err(LedgerError::io("read the rebase base", &onto_path, error)),
        };
        let pairs = decode_rewrite_map(&contents)
            .map_err(LedgerError::io_at("decode the rebase map", &map_path))?;
        return Ok(RewriteOperation { base, pairs });
    }
    Ok(RewriteOperation {
        base:  RewriteBase::TipReplacement,
        pairs: rewrites
            .iter()
            .map(|rewrite| RewriteMapPair {
                old: rewrite.previous.clone(),
                new: rewrite.proposed.clone(),
            })
            .collect(),
    })
}

/// Decode complete old/new nominations without accepting partial or malformed pairs.
fn decode_rewrite_map(contents: &str) -> io::Result<Vec<RewriteMapPair>> {
    contents
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            let mut fields = line.split_whitespace();
            let (Some(old), Some(new), None) = (fields.next(), fields.next(), fields.next()) else {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("invalid Git rewrite map pair on line {}", index + 1),
                ));
            };
            let parse = |value: &str| {
                value.parse().map_err(|error| {
                    io::Error::other(format!(
                        "invalid Git rewrite map pair on line {}: {error}",
                        index + 1
                    ))
                })
            };
            Ok(RewriteMapPair {
                old: parse(old)?,
                new: parse(new)?,
            })
        })
        .collect()
}

/// Move every active reservation's phase start onto the rewritten history of its branch.
///
/// `<phase_start_head>..HEAD` only means "the commits this phase authored" while the
/// proposed history still contains the anchor. A rebase makes that false with no signal
/// of its own, and drift then reads the new base's commits as this phase's work, raising
/// incursions against worktrees that did nothing and widening onto files nobody here
/// opened. Re-anchoring restores the range's meaning at the moment the branch moves.
///
/// The reservations are found by the branch each one recorded at claim time. Git refuses
/// to check one branch out in two worktrees at once, so a branch name identifies the
/// acting worktree even though the hook has already changed directory away from it.
pub(super) fn reanchor_rewritten_phases(
    worktree_context: &WorktreeContext,
    events: &[BranchRewriteEvent],
) -> Result<(), GateError> {
    let ledger = Ledger::open_without_compaction(worktree_context)?;
    let journal_mutation_actor = ledger::resolve_identity(worktree_context)?
        .journal_mutation_actor_for(CoordinationRunId::new());
    let repository = git::RepositorySnapshot::new(worktree_context.clone());
    let outcome = ledger
        .transact_reconciliation(
            journal_mutation_actor.worktree_id,
            journal_mutation_actor.coordination_run_id,
            |state| {
                let reservations = match state.reservations() {
                    Ok(reservations) => reservations,
                    Err(error) => {
                        return ReconciliationValidation::Reject(
                            GateTransactionRejection::Reconciliation(
                                GateReconciliationError::Reservation(error),
                            ),
                        );
                    },
                };
                ReconciliationValidation::Apply {
                    cover_actors:           std::collections::HashMap::default(),
                    operations:             resnapshot_operations(
                        &repository,
                        reservations,
                        events,
                    ),
                    recoverable_operations: Vec::new(),
                    action:                 (),
                }
            },
            |(), _, failures| Ok::<_, Infallible>(failures.head_maintenance.clone()),
        )
        .map_err(|error| match error {
            LedgerCommittedActionError::Transaction(error) => GateError::Transaction(error),
            LedgerCommittedActionError::Action(error) => match error {},
        })?;
    match outcome {
        LedgerReconciliationOutcome::Appended {
            output: maintenance,
            ..
        } => {
            maintenance.report();
            Ok(())
        },
        LedgerReconciliationOutcome::Rejected(rejection) => Err(rejection.into()),
    }
}

/// Compute one replacement anchor per active reservation the rewrites moved.
///
/// A reservation whose anchor git cannot recompute keeps the one it has. The branch has
/// already moved by the time this runs, so refusing the whole transaction would neither
/// undo the rewrite nor leave the ledger in a better state than a stale anchor does.
fn resnapshot_operations(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    events: &[BranchRewriteEvent],
) -> Vec<JournalOperation> {
    let mut operations = Vec::new();
    for reservation in reservations.iter() {
        if !matches!(reservation.lifecycle(), ReservationLifecycle::Active) {
            continue;
        }
        let ClaimHeadSnapshot::Branch { full_ref, .. } = reservation.head_snapshot() else {
            continue;
        };
        let Some(branch_rewrite_event) = events
            .iter()
            .find(|branch_rewrite_event| &branch_rewrite_event.branch.reference == full_ref)
        else {
            continue;
        };
        let phase_start = reservation.phase_start_head();
        let created = RewriteCreatedCommits::from_commits(
            branch_rewrite_event.created_commits.iter().cloned(),
        );
        let ActivePhaseAnchor::Replace(claim_snapshot) = active_phase_anchor(
            repository,
            reservation,
            &branch_rewrite_event.branch,
            &branch_rewrite_event.pairs,
            &created,
        ) else {
            continue;
        };
        if &claim_snapshot == phase_start.as_ref() {
            continue;
        }
        operations.push(JournalOperation::Resnapshot {
            reservation_id: reservation.id(),
            snapshot:       ReservationSnapshot::Active { claim_snapshot },
        });
    }
    operations
}

/// Whether a rewritten active phase has a justified replacement start.
enum ActivePhaseAnchor {
    /// The old anchor remains until a later rewrite can locate the phase.
    Preserve,
    /// Mapping with scoped replay, or the legacy patch inference, located this phase start.
    Replace(GitObjectId),
}

/// Keep conflict-resolved active work inside the interval a later checkpoint protects.
fn active_phase_anchor(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    rewrite: &BranchRewrite,
    pairs: &[RewriteMapPair],
    created: &RewriteCreatedCommits,
) -> ActivePhaseAnchor {
    let repository_root = repository.repository_root();
    let phase_start = reservation.phase_start_head().as_ref();
    let Ok(old_phase) = rewrite_phase_commits(repository_root, phase_start, &rewrite.previous)
    else {
        return ActivePhaseAnchor::Preserve;
    };
    if !pairs
        .iter()
        .any(|rewrite_map_pair| old_phase.contains(&rewrite_map_pair.old))
    {
        return git::rewritten_phase_anchor(
            repository,
            phase_start,
            &rewrite.previous,
            &rewrite.proposed,
        )
        .map_or(ActivePhaseAnchor::Preserve, ActivePhaseAnchor::Replace);
    }
    let Ok(history) = rewritten_first_parent_history(repository_root, &rewrite.proposed) else {
        return ActivePhaseAnchor::Preserve;
    };
    let PhaseRewriteMapping::Mapped(interval) =
        map_phase_interval(pairs, &old_phase, &history, created)
    else {
        return ActivePhaseAnchor::Preserve;
    };
    match git::scoped_patch_equivalence_with_target_history(
        repository_root,
        phase_start,
        reservation.scopes(),
        &rewrite.previous,
        &interval.protected_tip,
        ScopedPatchTargetHistory::MappedDestinations {
            commits: &interval.destinations,
        },
    ) {
        Ok(ScopedPatchComparison::Equivalent) => {
            ActivePhaseAnchor::Replace(interval.phase_start_head)
        },
        Ok(ScopedPatchComparison::Different | ScopedPatchComparison::Unavailable) | Err(_) => {
            ActivePhaseAnchor::Preserve
        },
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fmt::Write;
    use std::fs;
    use std::path::Path;

    use cargo_berth_test_support::CommandDeadlineExt as _;
    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::BranchRewrite;
    use super::ReferenceObject;
    use super::ReferenceUpdate;
    use super::RewriteBase;
    use super::read_rewrite_map;
    use crate::gate::rewrite_map::RewriteMapPair;
    use crate::ids::GitObjectId;

    #[test]
    fn malformed_pair_names_the_rebase_map() -> Result<(), Box<dyn Error>> {
        let root = tempdir()?;
        let backend = root.path().join("rebase-apply");
        fs::create_dir(&backend)?;
        let map = backend.join("rewritten");
        fs::write(&map, "\nincomplete")?;
        let error = read_rewrite_map(root.path(), &[])
            .err()
            .ok_or("expected a malformed pair")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot decode the rebase map at {}: invalid Git rewrite map pair on line 2",
                map.display()
            )
        );
        let valid = "a".repeat(40);
        for pair in [format!("bad {valid}"), format!("{valid} bad")] {
            fs::write(&map, format!("{valid} {valid}\n\n{pair}"))?;
            let failure = read_rewrite_map(root.path(), &[])
                .err()
                .ok_or("expected an invalid object id")?;
            assert_eq!(
                failure.to_string(),
                format!(
                    "Cannot decode the rebase map at {}: invalid Git rewrite map pair on line 3: invalid lowercase full git object identifier: bad",
                    map.display()
                )
            );
        }
        Ok(())
    }

    #[test]
    fn capture_preserves_many_to_one_pairs_from_both_rebase_backends() -> Result<(), Box<dyn Error>>
    {
        let old = "1111111111111111111111111111111111111111";
        let other_old = "2222222222222222222222222222222222222222";
        let new = "3333333333333333333333333333333333333333";
        for (backend, name) in [
            ("rebase-merge", "rewritten-list"),
            ("rebase-apply", "rewritten"),
        ] {
            let temp_dir = tempdir()?;
            fs::create_dir(temp_dir.path().join(backend))?;
            fs::write(
                temp_dir.path().join(backend).join(name),
                format!("{old} {new}\n{other_old} {new}\n"),
            )?;
            let expected_base = if backend == "rebase-merge" {
                fs::write(
                    temp_dir.path().join(backend).join("onto"),
                    format!("{old}\n"),
                )?;
                RewriteBase::RebaseOnto(old.parse()?)
            } else {
                RewriteBase::RecordedDestinations
            };
            let operation = read_rewrite_map(temp_dir.path(), &[])?;
            assert_eq!(operation.base, expected_base);
            assert_eq!(
                operation.pairs,
                vec![
                    RewriteMapPair {
                        old: old.parse()?,
                        new: new.parse()?,
                    },
                    RewriteMapPair {
                        old: other_old.parse()?,
                        new: new.parse()?,
                    },
                ]
            );
        }
        Ok(())
    }

    #[test]
    fn capture_nominates_tip_replacement_when_no_rebase_map_exists() -> Result<(), Box<dyn Error>> {
        let temp_dir = tempdir()?;
        let rewrite = BranchRewrite {
            reference: "refs/heads/topic".parse()?,
            previous:  "1111111111111111111111111111111111111111".parse()?,
            proposed:  "2222222222222222222222222222222222222222".parse()?,
        };
        let operation = read_rewrite_map(temp_dir.path(), std::slice::from_ref(&rewrite))?;
        assert_eq!(operation.base, RewriteBase::TipReplacement);
        assert_eq!(
            operation.pairs,
            vec![RewriteMapPair {
                old: rewrite.previous,
                new: rewrite.proposed,
            }]
        );
        Ok(())
    }

    #[test]
    fn uninterrupted_apply_capture_keeps_only_reachable_map_destinations()
    -> Result<(), Box<dyn Error>> {
        let temp_dir = tempdir()?;
        let root = temp_dir.path();
        git_output(root, &["init", "--quiet", "--initial-branch", "main"])?;
        git_output(root, &["config", "user.name", "Test User"])?;
        git_output(root, &["config", "user.email", "test@example.com"])?;
        let tree = git_output(root, &["mktree"])?;
        let base = git_output(root, &["commit-tree", &tree, "-m", "base"])?;
        let commit = |parent: &str, message: &str| {
            git_output(root, &["commit-tree", &tree, "-p", parent, "-m", message])
        };
        let old = commit(&base, "old topic")?;
        let other_old = commit(&old, "other old topic")?;
        let trunk = commit(&base, "intervening trunk")?;
        let onto = commit(&trunk, "new base")?;
        let proposed = commit(&onto, "rewritten topic")?;
        let other_new = commit(&proposed, "other rewritten topic")?;
        git_output(root, &["update-ref", "refs/heads/main", &onto])?;
        git_output(root, &["update-ref", "refs/heads/topic", &proposed])?;
        let rebase = root.join(".git/rebase-apply");
        fs::create_dir(&rebase)?;
        fs::write(
            rebase.join("rewritten"),
            format!("{old} {proposed}\n{other_old} {other_new}\n"),
        )?;
        assert!(!rebase.join("onto").exists());
        let rewrite = BranchRewrite {
            reference: "refs/heads/topic".parse()?,
            previous:  old.parse()?,
            proposed:  proposed.parse()?,
        };
        let operation = read_rewrite_map(&root.join(".git"), std::slice::from_ref(&rewrite))?;
        assert_eq!(operation.base, RewriteBase::RecordedDestinations);
        let events = super::capture_branch_rewrites(root, std::slice::from_ref(&rewrite))?;
        assert_eq!(events.len(), 1);
        let branch_rewrite_event = &events[0];
        assert_eq!(
            branch_rewrite_event.created_commits,
            vec![rewrite.proposed.clone()]
        );
        for excluded in [&trunk, &onto, &other_new] {
            assert!(
                !branch_rewrite_event
                    .created_commits
                    .contains(&excluded.parse()?)
            );
        }
        assert_eq!(
            branch_rewrite_event.pairs,
            vec![RewriteMapPair {
                old: rewrite.previous,
                new: rewrite.proposed.clone(),
            }]
        );
        let markers = super::permit::pending_branch_rewrite_markers(&root.join(".git"))?;
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].rewrite.pairs, branch_rewrite_event.pairs);
        assert_eq!(
            markers[0].rewrite.created_commits,
            branch_rewrite_event.created_commits
        );
        assert_eq!(markers[0].rewrite.new_tips, vec![rewrite.proposed]);
        Ok(())
    }

    #[test]
    fn zero_previous_apply_capture_recovers_the_branch_reflog_tip() -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        fixture.write_rebase_map("rebase-apply", "rewritten")?;
        let upper = &fixture.branches[1];
        git_output(
            fixture.directory.path(),
            &[
                "update-ref",
                &upper.reference.to_string(),
                &upper.proposed.to_string(),
            ],
        )?;
        let events = capture_zero_previous_update(&fixture, 1)?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].branch.previous, upper.previous);
        assert_eq!(events[0].pairs, fixture.pairs());
        assert_eq!(
            events[0].created_commits,
            vec![upper.proposed.clone(), fixture.branches[0].proposed.clone()]
        );
        let markers =
            super::permit::pending_branch_rewrite_markers(&fixture.directory.path().join(".git"))?;
        assert_eq!(markers.len(), 1);
        assert_eq!(
            markers[0].rewrite.created_commits,
            events[0].created_commits
        );
        Ok(())
    }

    #[test]
    fn stopped_apply_reflog_gap_keeps_the_unrecorded_split_commit() -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        fixture.write_stopped_apply_rebase(1)?;
        let root = fixture.directory.path();
        let upper = &fixture.branches[1];
        let tree = git_output(root, &["mktree"])?;
        let misleading_previous = git_output(
            root,
            &[
                "commit-tree",
                &tree,
                "-p",
                &upper.previous.to_string(),
                "-p",
                &fixture.split_first.to_string(),
                "-m",
                "earlier branch tip containing the original phase and first split",
            ],
        )?;
        for tip in [
            misleading_previous.clone(),
            upper.previous.to_string(),
            upper.proposed.to_string(),
        ] {
            git_output(root, &["update-ref", &upper.reference.to_string(), &tip])?;
        }
        // `git_output` deletes the reset reflog entry without rewriting adjacent records: @{1} now
        // names M, while the newest record still says the branch moved from orig-head to V.
        git_output(
            root,
            &["reflog", "delete", &format!("{}@{{1}}", upper.reference)],
        )?;
        let misleading_previous_git_object_id: GitObjectId = misleading_previous.parse()?;
        assert_eq!(
            super::branch_reflog_tip(root, &upper.reference, 0)?,
            upper.proposed
        );
        assert_eq!(
            super::branch_reflog_tip(root, &upper.reference, 1)?,
            misleading_previous_git_object_id
        );
        assert_ne!(misleading_previous_git_object_id, upper.previous);
        for rewrite_map_pair in fixture.pairs() {
            assert_eq!(
                crate::git::reachability(
                    root,
                    &rewrite_map_pair.old,
                    &misleading_previous_git_object_id
                )?,
                crate::git::Reachability::Ancestor
            );
        }
        assert_eq!(
            crate::git::reachability(
                root,
                &fixture.split_first,
                &misleading_previous_git_object_id
            )?,
            crate::git::Reachability::Ancestor
        );
        let events = capture_zero_previous_update(&fixture, 1)?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].branch.previous, upper.previous);
        let expected_created = vec![
            upper.proposed.clone(),
            fixture.branches[0].proposed.clone(),
            fixture.split_first.clone(),
        ];
        assert_eq!(events[0].created_commits, expected_created);
        assert_eq!(events[0].pairs, fixture.pairs());
        let markers = super::permit::pending_branch_rewrite_markers(&root.join(".git"))?;
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].rewrite.created_commits, expected_created);
        Ok(())
    }

    #[test]
    fn stopped_apply_skips_other_branch_creation_and_captures_its_own_update()
    -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        fixture.write_stopped_apply_rebase(1)?;
        let root = fixture.directory.path();
        let unrelated_reference_update = ReferenceUpdate {
            reference: "refs/heads/unrelated".parse()?,
            previous:  ReferenceObject::Absent,
            proposed:  ReferenceObject::Object(fixture.base.clone()),
        };
        git_output(
            root,
            &[
                "update-ref",
                &unrelated_reference_update.reference.to_string(),
                &fixture.base.to_string(),
            ],
        )?;
        assert!(super::branch_reflog_tip(root, &unrelated_reference_update.reference, 1).is_err());
        let rewrites = super::branch_rewrites(root, &[&unrelated_reference_update])?;
        assert!(super::capture_branch_rewrites(root, &rewrites)?.is_empty());
        assert!(super::permit::pending_branch_rewrite_markers(&root.join(".git"))?.is_empty());
        let upper = &fixture.branches[1];
        git_output(
            root,
            &[
                "update-ref",
                &upper.reference.to_string(),
                &upper.proposed.to_string(),
            ],
        )?;
        let own_reference_update = ReferenceUpdate {
            reference: upper.reference.clone(),
            previous:  ReferenceObject::Absent,
            proposed:  ReferenceObject::Object(upper.proposed.clone()),
        };
        let rewrites =
            super::branch_rewrites(root, &[&unrelated_reference_update, &own_reference_update])?;
        let events = super::capture_branch_rewrites(root, &rewrites)?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].branch.reference, upper.reference);
        assert_eq!(events[0].branch.previous, upper.previous);
        let markers = super::permit::pending_branch_rewrite_markers(&root.join(".git"))?;
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].rewrite.new_tips, vec![upper.proposed.clone()]);
        Ok(())
    }

    #[test]
    fn stopped_detached_apply_rebase_skips_branch_creation() -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        let root = fixture.directory.path();
        git_output(
            root,
            &["checkout", "--quiet", "--detach", &fixture.base.to_string()],
        )?;
        fixture.write_stopped_apply_rebase(1)?;
        let directory = root.join(".git/rebase-apply");
        fs::write(directory.join("head-name"), "detached HEAD\n")?;
        // `super::branch_rewrites` must skip detached branch creation before reading the rebase's
        // original tip.
        fs::remove_file(directory.join("orig-head"))?;
        git_output(root, &["branch", "side"])?;
        let update = ReferenceUpdate {
            reference: "refs/heads/side".parse()?,
            previous:  ReferenceObject::Absent,
            proposed:  ReferenceObject::Object(fixture.base.clone()),
        };
        assert!(super::branch_reflog_tip(root, &update.reference, 1).is_err());
        let rewrites = super::branch_rewrites(root, &[&update])?;
        assert!(rewrites.is_empty());
        assert!(super::capture_branch_rewrites(root, &rewrites)?.is_empty());
        assert!(super::permit::pending_branch_rewrite_markers(&root.join(".git"))?.is_empty());
        Ok(())
    }

    #[test]
    fn stopped_apply_recovery_needs_no_branch_reflog() -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        fixture.write_stopped_apply_rebase(1)?;
        let upper = &fixture.branches[1];
        let root = fixture.directory.path();
        git_output(
            root,
            &[
                "update-ref",
                &upper.reference.to_string(),
                &upper.proposed.to_string(),
            ],
        )?;
        git_output(
            root,
            &[
                "reflog",
                "expire",
                "--expire=all",
                &upper.reference.to_string(),
            ],
        )?;
        assert_eq!(
            git_output(root, &["reflog", "show", &upper.reference.to_string()])?,
            ""
        );
        assert!(super::branch_reflog_tip(root, &upper.reference, 1).is_err());
        let events = capture_zero_previous_update(&fixture, 1)?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].branch.previous, upper.previous);
        assert!(events[0].created_commits.contains(&fixture.split_first));
        Ok(())
    }

    #[test]
    fn stopped_apply_missing_invalid_or_unreadable_metadata_fails_without_a_marker()
    -> Result<(), Box<dyn Error>> {
        for name in ["orig-head", "head-name"] {
            for failure in ["missing", "empty", "invalid", "unreadable"] {
                let fixture = StackedRewriteFixture::new()?;
                fixture.write_stopped_apply_rebase(1)?;
                let path = fixture
                    .directory
                    .path()
                    .join(".git/rebase-apply")
                    .join(name);
                fs::remove_file(&path)?;
                match failure {
                    "empty" => fs::write(&path, " \t\n")?,
                    "invalid" if name == "head-name" => {
                        fs::write(&path, "refs/heads/invalid branch\n")?;
                    },
                    "invalid" => fs::write(&path, "invalid metadata\n")?,
                    "unreadable" => fs::create_dir(&path)?,
                    _ => {},
                }
                assert!(
                    capture_zero_previous_update(&fixture, 1).is_err(),
                    "{name}: {failure}"
                );
                assert!(
                    super::permit::pending_branch_rewrite_markers(
                        &fixture.directory.path().join(".git")
                    )?
                    .is_empty(),
                    "{name}: {failure}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn stopped_apply_original_tip_must_contain_every_old_map_commit() -> Result<(), Box<dyn Error>>
    {
        let fixture = StackedRewriteFixture::new()?;
        fixture.write_stopped_apply_rebase(1)?;
        fs::write(
            fixture.directory.path().join(".git/rebase-apply/orig-head"),
            fixture.branches[0].previous.to_string(),
        )?;
        assert_zero_previous_capture_failure(&fixture, 1, "does not contain every old map commit")
    }

    #[test]
    fn zero_previous_without_an_apply_map_keeps_skipping_capture() -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        assert!(capture_zero_previous_update(&fixture, 1)?.is_empty());
        assert!(
            super::permit::pending_branch_rewrite_markers(&fixture.directory.path().join(".git"))?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn mismatched_newest_apply_reflog_entry_fails_capture_without_a_marker()
    -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        fixture.write_rebase_map("rebase-apply", "rewritten")?;
        // `fixture.branches[1]` still names its old tip, so its newest reflog entry cannot prove
        // the update.
        let branch = &fixture.branches[1];
        let error = capture_zero_previous_update(&fixture, 1)
            .err()
            .ok_or("capture accepted a mismatched reflog")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot verify the apply rebase branch reflog at {}: the reflog for {} does not end at proposed tip {}",
                fixture.directory.path().canonicalize()?.display(),
                branch.reference,
                branch.proposed,
            )
        );
        assert!(
            super::permit::pending_branch_rewrite_markers(&fixture.directory.path().join(".git"))?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn apply_reflog_previous_must_contain_every_old_map_commit() -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        fixture.write_rebase_map("rebase-apply", "rewritten")?;
        let lower_branch_rewrite = &fixture.branches[0];
        git_output(
            fixture.directory.path(),
            &[
                "update-ref",
                &lower_branch_rewrite.reference.to_string(),
                &lower_branch_rewrite.proposed.to_string(),
            ],
        )?;
        assert_zero_previous_capture_failure(&fixture, 0, "does not contain every old map commit")
    }

    #[test]
    fn missing_apply_branch_reflog_fails_capture_without_a_marker() -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        fixture.write_rebase_map("rebase-apply", "rewritten")?;
        let upper = &fixture.branches[1];
        git_output(
            fixture.directory.path(),
            &[
                "update-ref",
                &upper.reference.to_string(),
                &upper.proposed.to_string(),
            ],
        )?;
        git_output(
            fixture.directory.path(),
            &[
                "reflog",
                "expire",
                "--expire=all",
                &fixture.branches[1].reference.to_string(),
            ],
        )?;
        assert_zero_previous_capture_failure(&fixture, 1, "rev-parse")
    }

    /// Exercise committed branch discovery and capture with Git's omitted previous value.
    fn capture_zero_previous_update(
        fixture: &StackedRewriteFixture,
        branch: usize,
    ) -> Result<Vec<super::BranchRewriteEvent>, super::GateError> {
        let rewrite = &fixture.branches[branch];
        let update = ReferenceUpdate {
            reference: rewrite.reference.clone(),
            previous:  ReferenceObject::Absent,
            proposed:  ReferenceObject::Object(rewrite.proposed.clone()),
        };
        let rewrites = super::branch_rewrites(fixture.directory.path(), &[&update])?;
        super::capture_branch_rewrites(fixture.directory.path(), &rewrites)
    }

    /// Refuse unverifiable previous history before any branch marker can be persisted.
    fn assert_zero_previous_capture_failure(
        fixture: &StackedRewriteFixture,
        branch: usize,
        reason: &str,
    ) -> Result<(), Box<dyn Error>> {
        let error = capture_zero_previous_update(fixture, branch)
            .err()
            .ok_or_else(|| std::io::Error::other("unverifiable apply capture succeeded"))?;
        assert!(error.to_string().contains(reason), "{error}");
        assert!(
            super::permit::pending_branch_rewrite_markers(&fixture.directory.path().join(".git"))?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn branch_markers_keep_only_pairs_in_their_created_history() -> Result<(), Box<dyn Error>> {
        for stacked in [false, true] {
            let directory = tempdir()?;
            let root = directory.path();
            git_output(root, &["init", "--quiet", "--initial-branch", "main"])?;
            git_output(root, &["config", "user.name", "Test User"])?;
            git_output(root, &["config", "user.email", "test@example.com"])?;
            let tree = git_output(root, &["mktree"])?;
            let base = git_output(root, &["commit-tree", &tree, "-m", "base"])?;
            let old_a = git_output(root, &["commit-tree", &tree, "-p", &base, "-m", "old a"])?;
            let old_b_base = if stacked { &old_a } else { &base };
            let old_b = git_output(
                root,
                &["commit-tree", &tree, "-p", old_b_base, "-m", "old b"],
            )?;
            let new_a = git_output(root, &["commit-tree", &tree, "-p", &base, "-m", "new a"])?;
            let new_b_base = if stacked { &new_a } else { &base };
            let new_b = git_output(
                root,
                &["commit-tree", &tree, "-p", new_b_base, "-m", "new b"],
            )?;
            for (reference, tip) in [
                ("refs/heads/main", &base),
                ("refs/heads/a", &new_a),
                ("refs/heads/b", &new_b),
            ] {
                git_output(root, &["update-ref", reference, tip])?;
            }
            let rewrites = [
                BranchRewrite {
                    reference: "refs/heads/a".parse()?,
                    previous:  old_a.parse()?,
                    proposed:  new_a.parse()?,
                },
                BranchRewrite {
                    reference: "refs/heads/b".parse()?,
                    previous:  old_b.parse()?,
                    proposed:  new_b.parse()?,
                },
            ];
            let rebase = root.join(".git/rebase-merge");
            fs::create_dir(&rebase)?;
            fs::write(rebase.join("onto"), &base)?;
            fs::write(
                rebase.join("rewritten-list"),
                format!("{old_a} {new_a}\n{old_b} {new_b}\n"),
            )?;
            let events = super::capture_branch_rewrites(root, &rewrites)?;
            assert_eq!(events.len(), 2);
            let markers = super::permit::pending_branch_rewrite_markers(&root.join(".git"))?;
            assert_eq!(markers.len(), 2);
            for (event, marker) in events.iter().zip(&markers) {
                assert_eq!(event.pairs, marker.rewrite.pairs);
                assert_eq!(event.created_commits, marker.rewrite.created_commits);
            }
            assert_eq!(
                markers[0].rewrite.pairs,
                vec![RewriteMapPair {
                    old: old_a.parse()?,
                    new: new_a.parse()?,
                }]
            );
            let expected_b = if stacked { 2 } else { 1 };
            assert_eq!(markers[1].rewrite.pairs.len(), expected_b);
            assert!(
                markers[1]
                    .rewrite
                    .pairs
                    .iter()
                    .any(|pair| pair.old.to_string() == old_b)
            );
            assert_eq!(
                markers[1]
                    .rewrite
                    .pairs
                    .iter()
                    .any(|pair| pair.old.to_string() == old_a),
                stacked
            );
        }
        Ok(())
    }

    #[test]
    fn upper_capture_keeps_the_split_after_lower_moves_first() -> Result<(), Box<dyn Error>> {
        assert_stacked_capture_order([0, 1])
    }

    #[test]
    fn lower_capture_keeps_the_split_after_upper_moves_first() -> Result<(), Box<dyn Error>> {
        assert_stacked_capture_order([1, 0])
    }

    /// Exercise separate committed transactions sharing one still-live rebase map.
    fn assert_stacked_capture_order(order: [usize; 2]) -> Result<(), Box<dyn Error>> {
        for (backend, name) in [
            ("rebase-merge", "rewritten-list"),
            ("rebase-apply", "rewritten"),
        ] {
            let fixture = StackedRewriteFixture::new()?;
            fixture.write_stopped_rebase(backend, name)?;
            for index in order {
                let rewrite = &fixture.branches[index];
                git_output(
                    fixture.directory.path(),
                    &[
                        "update-ref",
                        &rewrite.reference.to_string(),
                        &rewrite.proposed.to_string(),
                    ],
                )?;
                let events = super::capture_branch_rewrites(
                    fixture.directory.path(),
                    std::slice::from_ref(rewrite),
                )?;
                assert_eq!(events.len(), 1);
                let branch_rewrite_event = &events[0];
                let mut expected_created = vec![
                    fixture.branches[0].proposed.clone(),
                    fixture.split_first.clone(),
                ];
                if index == 1 {
                    expected_created.insert(0, fixture.branches[1].proposed.clone());
                }
                assert_eq!(branch_rewrite_event.created_commits, expected_created);
                assert_eq!(branch_rewrite_event.pairs, fixture.pairs()[..=index]);
                let markers = super::permit::pending_branch_rewrite_markers(
                    &fixture.directory.path().join(".git"),
                )?;
                let pending_branch_rewrite_marker = markers
                    .iter()
                    .find(|pending_branch_rewrite_marker| {
                        pending_branch_rewrite_marker.rewrite.new_tips
                            == vec![rewrite.proposed.clone()]
                    })
                    .ok_or_else(|| std::io::Error::other("branch marker missing"))?;
                assert_eq!(
                    pending_branch_rewrite_marker.rewrite.created_commits,
                    expected_created
                );
                assert_eq!(
                    pending_branch_rewrite_marker.rewrite.pairs,
                    branch_rewrite_event.pairs
                );
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_or_unreadable_onto_fails_capture_without_a_marker() -> Result<(), Box<dyn Error>> {
        for (backend, name) in [
            ("rebase-merge", "rewritten-list"),
            ("rebase-apply", "rewritten"),
        ] {
            for failure in ["invalid", "unreadable"] {
                assert_onto_failure(backend, name, failure)?;
            }
        }
        Ok(())
    }

    #[test]
    fn merge_map_without_onto_fails_capture_without_a_marker() -> Result<(), Box<dyn Error>> {
        assert_onto_failure("rebase-merge", "rewritten-list", "missing")
    }

    /// Reject a backend's damaged boundary even when the other backend has a valid one.
    fn assert_onto_failure(backend: &str, name: &str, failure: &str) -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        fixture.write_stopped_rebase(backend, name)?;
        let onto = fixture
            .directory
            .path()
            .join(".git")
            .join(backend)
            .join("onto");
        fs::remove_file(&onto)?;
        match failure {
            "invalid" => fs::write(&onto, "not an object id\n")?,
            "unreadable" => fs::create_dir(&onto)?,
            _ => {},
        }
        let other_backend = if backend == "rebase-merge" {
            "rebase-apply"
        } else {
            "rebase-merge"
        };
        let other_directory = fixture.directory.path().join(".git").join(other_backend);
        fs::create_dir(&other_directory)?;
        fs::write(other_directory.join("onto"), fixture.base.to_string())?;
        assert!(
            super::capture_branch_rewrites(fixture.directory.path(), &fixture.branches).is_err(),
            "{backend}: {failure}"
        );
        assert!(
            super::permit::pending_branch_rewrite_markers(&fixture.directory.path().join(".git"))?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn tip_replacement_without_a_map_captures_the_proposed_commit() -> Result<(), Box<dyn Error>> {
        let fixture = StackedRewriteFixture::new()?;
        let root = fixture.directory.path();
        let tree = git_output(root, &["mktree"])?;
        let proposed = git_output(
            root,
            &[
                "commit-tree",
                &tree,
                "-p",
                &fixture.base.to_string(),
                "-m",
                "amended lower",
            ],
        )?;
        let rewrite = BranchRewrite {
            reference: fixture.branches[0].reference.clone(),
            previous:  fixture.branches[0].previous.clone(),
            proposed:  proposed.parse()?,
        };
        git_output(
            root,
            &["update-ref", &rewrite.reference.to_string(), &proposed],
        )?;
        let events = super::capture_branch_rewrites(root, std::slice::from_ref(&rewrite))?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].created_commits, vec![rewrite.proposed.clone()]);
        assert_eq!(
            events[0].pairs,
            vec![RewriteMapPair {
                old: rewrite.previous,
                new: rewrite.proposed,
            }]
        );
        let markers = super::permit::pending_branch_rewrite_markers(&root.join(".git"))?;
        assert_eq!(markers.len(), 1);
        assert_eq!(
            markers[0].rewrite.created_commits,
            events[0].created_commits
        );
        Ok(())
    }

    /// A split lower commit and its replayed upper commit before either branch moves.
    struct StackedRewriteFixture {
        /// The repository retaining the old and rewritten commit graphs.
        directory:   TempDir,
        /// The operation boundary shared by both branch events.
        base:        GitObjectId,
        /// The unrecorded first half of the lower commit's split.
        split_first: GitObjectId,
        /// The lower and upper branch rewrites, in that order.
        branches:    [BranchRewrite; 2],
    }

    impl StackedRewriteFixture {
        /// Build T->A->B and T->S1->S2->B' without moving either old branch.
        fn new() -> Result<Self, Box<dyn Error>> {
            let directory = cargo_berth_test_support::copy_git_repository_seed(
                "stacked-rewrite-history",
                Self::build_seed,
            );
            let [
                base,
                old_lower,
                old_upper,
                split_first,
                new_lower,
                new_upper,
            ]: [String; 6] = serde_json::from_slice(&fs::read(
                directory.path().join(".git/fixture-commit-ids.json"),
            )?)?;
            Ok(Self {
                directory,
                base: base.parse()?,
                split_first: split_first.parse()?,
                branches: [
                    BranchRewrite {
                        reference: "refs/heads/lower".parse()?,
                        previous:  old_lower.parse()?,
                        proposed:  new_lower.parse()?,
                    },
                    BranchRewrite {
                        reference: "refs/heads/upper".parse()?,
                        previous:  old_upper.parse()?,
                        proposed:  new_upper.parse()?,
                    },
                ],
            })
        }

        fn build_seed(root: &Path) -> Result<(), Box<dyn Error>> {
            git_output(root, &["init", "--quiet", "--initial-branch", "main"])?;
            git_output(root, &["config", "user.name", "Test User"])?;
            git_output(root, &["config", "user.email", "test@example.com"])?;
            let tree = git_output(root, &["mktree"])?;
            let base = git_output(root, &["commit-tree", &tree, "-m", "base"])?;
            let commit = |parent: &str, message: &str| {
                git_output(root, &["commit-tree", &tree, "-p", parent, "-m", message])
            };
            let old_lower = commit(&base, "old lower")?;
            let old_upper = commit(&old_lower, "old upper")?;
            let split_first = commit(&base, "first split")?;
            let new_lower = commit(&split_first, "second split")?;
            let new_upper = commit(&new_lower, "rewritten upper")?;
            for (reference, tip) in [
                ("refs/heads/main", &base),
                ("refs/heads/lower", &old_lower),
                ("refs/heads/upper", &old_upper),
            ] {
                git_output(root, &["update-ref", reference, tip])?;
            }
            fs::write(
                root.join(".git/fixture-commit-ids.json"),
                serde_json::to_vec(&[
                    base,
                    old_lower,
                    old_upper,
                    split_first,
                    new_lower,
                    new_upper,
                ])?,
            )?;
            Ok(())
        }

        /// Read the complete operation map, including the other branch's nomination.
        fn pairs(&self) -> Vec<RewriteMapPair> {
            self.branches
                .iter()
                .map(|branch| RewriteMapPair {
                    old: branch.previous.clone(),
                    new: branch.proposed.clone(),
                })
                .collect()
        }

        /// Record a stopped rebase's map and base; the apply backend writes onto on stopping.
        fn write_stopped_rebase(&self, backend: &str, name: &str) -> Result<(), Box<dyn Error>> {
            self.write_rebase_map(backend, name)?;
            let directory = self.directory.path().join(".git").join(backend);
            fs::write(directory.join("onto"), format!("{}\n", self.base))?;
            Ok(())
        }

        /// Record the branch identity and original tip that a stopped apply rebase saves.
        fn write_stopped_apply_rebase(&self, branch: usize) -> Result<(), Box<dyn Error>> {
            self.write_stopped_rebase("rebase-apply", "rewritten")?;
            let directory = self.directory.path().join(".git/rebase-apply");
            fs::write(
                directory.join("head-name"),
                format!("{}\n", self.branches[branch].reference),
            )?;
            fs::write(
                directory.join("orig-head"),
                format!("{}\n", self.branches[branch].previous),
            )?;
            Ok(())
        }

        /// Record only the map, as an uninterrupted apply backend does.
        fn write_rebase_map(&self, backend: &str, name: &str) -> Result<(), Box<dyn Error>> {
            let directory = self.directory.path().join(".git").join(backend);
            fs::create_dir(&directory)?;
            let mut contents = String::new();
            for pair in self.pairs() {
                writeln!(contents, "{} {}", pair.old, pair.new)?;
            }
            fs::write(directory.join(name), contents)?;
            Ok(())
        }
    }

    /// Run a fixture Git command, keeping failures visible to the unit test.
    fn git_output(root: &Path, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = cargo_berth_test_support::fixture_git_command()
            .args(arguments)
            .current_dir(root)
            .bounded_output()?;
        if !output.status.success() {
            return Err(std::io::Error::other(String::from_utf8_lossy(&output.stderr)).into());
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }
}
