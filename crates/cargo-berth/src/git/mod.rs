//! The small git subprocess surface required by the ledger.
//!
//! Each submodule owns one git concept and the types that describe its answers:
//! subprocess execution and its literal arguments, the single failure type, object
//! resolution, commit reachability, path attribution, scoped patch comparison,
//! merge-conflict coverage, reference reads and updates, repository discovery, and
//! pending worktree operations.
//! This root declares them and re-exports the names the rest of the crate uses.

mod accepted_files;
mod ancestor_set;
mod checkpoint_evidence;
#[cfg_attr(test, path = "child_tests.rs")]
mod child;
mod command;
mod conflict;
mod constants;
mod discovery;
mod error;
mod failed_merge;
mod history;
mod installation;
mod merge_base;
mod merge_settings;
mod object;
mod parent_graph;
mod patch;
mod path_patches;
mod paths;
mod protocol;
mod reachability;
mod read;
mod refs;
mod remote;
mod saved_log;
mod saved_merge;
mod snapshot;
mod spawn_lock;
mod target_introductions;
mod timing;
mod trunk_merge_index;
mod work;
mod worktree;
mod worktree_operation;

#[cfg(test)]
mod fixture;
#[cfg(test)]
#[path = "../../tests/support/fixtures/command_deadline.rs"]
mod fixture_commands;
#[cfg(test)]
pub(crate) mod slow_log_fixture;
#[cfg(test)]
#[path = "../../tests/support/fixtures/spawn_observation.rs"]
mod spawn_observation;
#[cfg(test)]
#[path = "../../tests/support/fixtures/test_process_group.rs"]
mod test_process_group;

pub(crate) use accepted_files::PathDifferences;
pub(crate) use accepted_files::ReplayedChange;
pub(crate) use accepted_files::UnlandedAcceptedFiles;
pub(crate) use accepted_files::differing_files;
pub(crate) use accepted_files::has_same_content;
pub(crate) use accepted_files::path_differences;
pub(crate) use accepted_files::replayed_change;
pub(crate) use accepted_files::rewritten_accepted_files;
pub(crate) use checkpoint_evidence::CheckpointEvidenceStep;
pub(crate) use child::GIT_PROCESSES;
pub(crate) use command::GitReply;
#[cfg(test)]
pub(crate) use command::command_fixture;
pub(crate) use command::query;
pub(crate) use command::with_spawn_lock;
pub(crate) use constants::EXECUTE_PERMISSION_BITS;
pub(crate) use constants::FAILED_MERGES_FILE;
pub(crate) use constants::GIT_DIR_PREFIX;
pub(crate) use constants::GIT_IGNORE_MISSING_ARG;
pub(crate) use constants::GIT_LOCAL_BRANCH_REF_PREFIX;
pub(crate) use constants::OLD_SAVED_MERGES_FILE;
pub(crate) use constants::SAVED_MERGES_FILE;
pub(crate) use constants::UNUSED_ENTRY_REMOVAL_ADVICE;
pub(crate) use discovery::hooks_directory;
pub(crate) use error::GitError;
pub(crate) use error::GitOutputSource;
pub(crate) use error::bounded_git_stderr;
#[cfg(test)]
pub(crate) use fixture::HistoryCommit;
#[cfg(test)]
pub(crate) use fixture::import_commits;
#[cfg(test)]
pub(crate) use fixture::import_line;
#[cfg(test)]
pub(crate) use fixture::path_log;
#[cfg(test)]
pub(crate) use fixture::run_git;
#[cfg(test)]
pub(crate) use fixture_commands::ChildDeadlineExt;
#[cfg(test)]
pub(crate) use fixture_commands::CommandDeadlineExt;
#[cfg(test)]
pub(crate) use fixture_commands::command_output;
pub(crate) use history::HolderTipPaths;
pub(crate) use history::RewritePhaseRange;
pub(crate) use history::WarningHistory;
pub(crate) use history::kept_holder_paths;
pub(crate) use history::matching_holder_paths;
pub(crate) use history::merge_details;
pub(crate) use object::OperationObjectReader;
pub(crate) use patch::HistoricalIntegrationCandidateDiscovery;
pub(crate) use patch::ScopedPatchComparison;
pub(crate) use patch::ScopedPatchComparisonError;
pub(crate) use patch::ScopedPatchTargetHistory;
pub(crate) use patch::UnprovenPhasePart;
pub(crate) use patch::compare_scoped_patch;
pub(crate) use patch::discover_historical_integration_candidate;
pub(crate) use patch::first_unproven_part;
pub(crate) use patch::rewritten_phase_anchor;
pub(crate) use patch::scoped_patch_equivalence;
pub(crate) use patch::scoped_patch_equivalence_with_target_history;
pub(crate) use paths::BlockingCheckpointClaim;
pub(crate) use paths::CheckpointOwnershipCheck;
pub(crate) use paths::CheckpointPathOwnership;
pub(crate) use paths::CheckpointRangeIntersection;
pub(crate) use paths::CheckpointRefusal;
pub(crate) use paths::CommitPathCheck;
pub(crate) use paths::CommitPaths;
pub(crate) use paths::ForeignCheckpointWork;
pub(crate) use paths::INCURSION_ATTRIBUTION_RECORD_MARKER;
pub(crate) use paths::MarkedLogError;
pub(crate) use paths::OpenCheckpointOwner;
pub(crate) use paths::UnownedCheckpointPath;
pub(crate) use paths::UnprovedEndedWork;
pub(crate) use paths::checkout_imported_linear_candidate;
pub(crate) use paths::checkpoint_ancestry;
pub(crate) use paths::checkpoint_range_intersection;
pub(crate) use paths::commit_range_touches_only;
pub(crate) use paths::files_changed_since;
pub(crate) use paths::files_without_commits_since;
pub(crate) use paths::first_parent_commit_paths;
pub(crate) use paths::incursion_path_log;
pub(crate) use paths::marked_log_records;
pub(crate) use paths::merge_bases;
pub(crate) use paths::phase_committed_path_diffs;
pub(crate) use paths::require_checkpoint_ancestry;
pub(crate) use paths::unlanded_commit_paths_fit;
pub(crate) use reachability::AheadBehind;
pub(crate) use reachability::CandidateHeadReachability;
pub(crate) use reachability::CheckoutChanges;
pub(crate) use reachability::CommitCandidateReachability;
pub(crate) use reachability::CommitListExtent;
pub(crate) use reachability::CommitTargetReachability;
pub(crate) use reachability::CommitTargetReachabilityObservation;
pub(crate) use reachability::EnrollmentMerges;
pub(crate) use reachability::FirstParentChain;
pub(crate) use reachability::HEAD_COMMIT_LIMIT;
pub(crate) use reachability::HeadArrival;
pub(crate) use reachability::HeadCommitRecord;
pub(crate) use reachability::PathLogRange;
pub(crate) use reachability::PhaseMergeHistory;
pub(crate) use reachability::PhaseStartTargetFirstParentHistories;
pub(crate) use reachability::ProtectedTipSuccessorHeadClassification;
pub(crate) use reachability::ProtectedTipSuccessorHeads;
pub(crate) use reachability::Reachability;
pub(crate) use reachability::ReservationCheckpointCommits;
pub(crate) use reachability::ResolvedBatchCommitCandidates;
pub(crate) use reachability::RewriteJudgmentHistory;
pub(crate) use reachability::RewritePhase;
pub(crate) use reachability::SkippedMergeReason;
pub(crate) use reachability::UnrecordedCommits;
#[cfg(test)]
pub(crate) use reachability::WarningCommits;
pub(crate) use reachability::ahead_behind_for_heads;
pub(crate) use reachability::branch_commit_reachability;
pub(crate) use reachability::commits_in_intervals;
pub(crate) use reachability::commits_outside_origin_basis;
pub(crate) use reachability::commits_without_branch;
pub(crate) use reachability::descendant_commits;
pub(crate) use reachability::head_commit_reachability;
pub(crate) use reachability::head_commit_record;
pub(crate) use reachability::incursion_range_commits;
pub(crate) use reachability::newly_reachable_commits;
pub(crate) use reachability::reachability;
pub(crate) use reachability::reachability_to_target;
pub(crate) use reachability::reachable_commits;
pub(crate) use reachability::reservation_checkpoint_commits;
pub(crate) use reachability::unit_write_history;
pub(crate) use read::files_that_status_can_show;
pub(crate) use read::has_complete_history;
pub(crate) use refs::AppendedRecords;
pub(crate) use refs::DeferredMaintenance;
pub(crate) use refs::HeadAttachment;
pub(crate) use refs::HeldCommits;
pub(crate) use refs::IntegrationProofRef;
pub(crate) use refs::LocalBranchRenameTargetResolution;
pub(crate) use refs::LocalTargetUpstream;
pub(crate) use refs::PreparedRetentionRefTransaction;
pub(crate) use refs::ReferenceLookup;
pub(crate) use refs::RemoteBranchCopy;
pub(crate) use refs::ReservationRetentionRefRepair;
pub(crate) use refs::RetentionMaintenance;
pub(crate) use refs::RetireHeads;
pub(crate) use refs::branch_object_id;
pub(crate) use refs::capture_head_warnings;
pub(crate) use refs::delete_kept_work_ref;
pub(crate) use refs::delete_reservation_retention_refs;
pub(crate) use refs::head_object_id;
pub(crate) use refs::held_commits;
pub(crate) use refs::keep_commits_of_earlier_ends;
pub(crate) use refs::kept_work_ref_name;
pub(crate) use refs::local_branch_rename_target_resolution;
pub(crate) use refs::local_target_upstream;
pub(crate) use refs::protect_batch_heads;
pub(crate) use refs::protect_claim;
pub(crate) use refs::protect_unrecorded_commits;
pub(crate) use refs::reference_lookup;
pub(crate) use refs::remove_landed_kept_work;
pub(crate) use refs::remove_references;
pub(crate) use refs::reservation_retention_ref_name;
pub(crate) use refs::update_local_branch;
pub(crate) use refs::write_kept_work_ref;
pub(crate) use refs::write_reservation_retention_ref;
pub(crate) use remote::RemoteReadDeadline;
pub(crate) use remote::UpstreamFetchError;
pub(crate) use remote::fetch_upstream;
pub(crate) use snapshot::CheckoutStatus;
pub(crate) use snapshot::EditedPathStatus;
pub(crate) use snapshot::FailedGitRead;
pub(crate) use snapshot::HolderFilesRead;
pub(crate) use snapshot::HolderFilesRequest;
pub(crate) use snapshot::RepositorySnapshot;
pub(crate) use snapshot::SCOPE_COMPARISON_MICROSECONDS;
pub(crate) use snapshot::SCOPE_COMPARISONS;
pub(crate) use snapshot::STATUS_MICROSECONDS;
pub(crate) use snapshot::STATUS_PROCESSOR_MICROSECONDS;
pub(crate) use snapshot::STATUS_READS;
#[cfg(test)]
use spawn_observation::SpawnContention;
#[cfg(test)]
use spawn_observation::observe_spawn_contention;
#[cfg(test)]
pub(crate) use test_process_group::TestProcessGroup;
pub(crate) use timing::FinishedGit;
pub(crate) use timing::LogKind;
pub(crate) use timing::LogReason;
pub(crate) use timing::MergePurpose;
pub(crate) use timing::PathLogHistory;
pub(crate) use timing::await_drift_selection;
pub(crate) use timing::record_holder_group;
pub(crate) use timing::requested_reservations;
pub(crate) use trunk_merge_index::TrunkMergeIndex;
pub(crate) use worktree::ObservedWorktreeHead;
pub(crate) use worktree::WorktreeHeadComparison;
pub(crate) use worktree::registration_directory;
pub(crate) use worktree_operation::WorktreeOperation;
pub(crate) use worktree_operation::WorktreeSettlement;
