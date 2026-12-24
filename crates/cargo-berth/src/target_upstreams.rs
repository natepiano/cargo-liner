//! The upstream reads that must confirm a merge before its reservation ends.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::panic;
use std::path::Path;
use std::thread;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use crate::constants::NO_REMOTE_READ_ENVIRONMENT;
use crate::edge::EdgeJudgingTarget;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::GitError;
use crate::git::IntegrationProofRef;
use crate::git::OperationObjectReader;
use crate::git::Reachability;
use crate::git::RemoteBranchCopy;
use crate::git::RemoteReadDeadline;
use crate::git::UpstreamFetchError;
use crate::ids::ReservationId;
use crate::ledger::IntegrationTarget;
use crate::reservation::Reservation;
use crate::reservation::ReservationEvidenceState;
use crate::worktree::WorktreeHead;

/// Whether a caller may read target branches from their remotes.
#[derive(Clone, Copy)]
pub(crate) enum TargetUpstreamReads {
    /// Read each branch that a merged reservation needs, once, outside the journal lock.
    Allowed,
    /// Make no network read; a later command ends the merged reservations.
    Deferred,
}

/// What one command knows about the upstreams that its merged reservations depend on.
#[derive(Clone, Default)]
pub(crate) struct TargetUpstreams {
    /// Branches that this command read from their remotes.
    read:       BTreeSet<IntegrationTarget>,
    /// Merged reservations that stay open, because nothing confirmed their branch.
    awaiting:   BTreeMap<IntegrationTarget, BTreeSet<ReservationId>>,
    /// Branches with no upstream whose local ref ended a reservation.
    local_only: BTreeSet<IntegrationTarget>,
    /// Failed reads of this command.
    unread:     Vec<UnreadTargetUpstream>,
    /// The end of the time for all remote reads, set at the first read.
    deadline:   Option<RemoteReadDeadline>,
}

/// How far this command can trust the ref that judges a merge into one branch.
enum TargetConfirmation {
    /// The branch has no upstream, so its local ref is the only answer.
    LocalOnly,
    /// The branch follows a local ref, or this command read its upstream.
    Confirmed,
    /// Only the remote can confirm a merge.
    AwaitsRead,
}

/// One target branch that this command did not read from its remote.
#[derive(Clone, Debug)]
pub(crate) struct UnreadTargetUpstream {
    pub(crate) target: IntegrationTarget,
    /// The remote that this command asked. It is absent when the command asked none.
    remote:            Option<String>,
    pub(crate) reason: UnreadTargetReason,
}

/// Why this command did not read a target branch from its remote.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "unread_target_reason")]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum UnreadTargetReason {
    /// The remote gave no answer in time, or Git refused the read.
    RemoteFailed {
        /// What Git reported.
        detail: String,
    },
    /// The remote no longer has the branch.
    BranchMissing,
    /// The caller permits no remote read.
    ReadsDisabled,
}

impl UnreadTargetUpstream {
    /// The next step for one reservation that waits for this branch.
    pub(crate) fn release_step(&self, reservation_id: ReservationId) -> String {
        match &self.reason {
            UnreadTargetReason::RemoteFailed { detail } => format!(
                "Run `cargo-berth release {reservation_id}` again when the network works. Cause: {detail}"
            ),
            UnreadTargetReason::BranchMissing => format!(
                "If the work goes to a different branch, run `cargo-berth retarget {reservation_id} --target <branch>`. If the work landed, run `cargo-berth resolve {reservation_id} --integrated-as <commit>`."
            ),
            UnreadTargetReason::ReadsDisabled => format!(
                "To confirm the merge, run `cargo-berth release {reservation_id}` without that variable."
            ),
        }
    }

    /// The next step for every reservation that waits for this branch.
    fn board_step(&self, awaiting: Option<&BTreeSet<ReservationId>>) -> String {
        let open = "Merged reservations on it stay open for now.";
        match &self.reason {
            UnreadTargetReason::RemoteFailed { detail } => format!("{open} Cause: {detail}"),
            UnreadTargetReason::BranchMissing => {
                awaiting
                    .into_iter()
                    .flatten()
                    .fold(open.to_owned(), |mut text, id| {
                        text.push(' ');
                        text.push_str(&self.release_step(*id));
                        text
                    })
            },
            UnreadTargetReason::ReadsDisabled => format!(
                "{open} To confirm the merge, run `cargo-berth board` without that variable."
            ),
        }
    }
}

impl Display for UnreadTargetUpstream {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let branch = self.target.short_name();
        let remote = self.remote.as_deref().unwrap_or("its remote");
        match self.reason {
            UnreadTargetReason::RemoteFailed { .. } => {
                write!(formatter, "Cannot read the branch {branch} from {remote}.")
            },
            UnreadTargetReason::BranchMissing => {
                write!(formatter, "No branch {branch} exists on {remote}.")
            },
            UnreadTargetReason::ReadsDisabled => write!(
                formatter,
                "The merge into the branch {branch} is not confirmed, because {NO_REMOTE_READ_ENVIRONMENT}=1 permits no remote read."
            ),
        }
    }
}

/// Whether a merged reservation can end in this pass.
pub(crate) enum MergeConfirmation {
    Confirmed,
    Withheld,
}

/// Whether a pass after the reads can find newer refs.
pub(crate) enum UpstreamReadOutcome {
    Updated,
    Unchanged,
}

impl TargetUpstreams {
    /// Start the next pass of the same command with the branches that are already read.
    pub(crate) fn for_next_pass(&self) -> Self {
        Self {
            read:       self.read.clone(),
            awaiting:   BTreeMap::new(),
            local_only: self.local_only.clone(),
            unread:     self.unread.clone(),
            deadline:   self.deadline,
        }
    }

    /// Let a merged reservation end when its branch is local or this command read its upstream.
    /// Record every other branch, so that the caller can read it outside the journal lock.
    pub(crate) fn confirm_merge(
        &mut self,
        objects: &OperationObjectReader,
        snapshot: &RepositorySnapshot,
        reservation_id: ReservationId,
    ) -> MergeConfirmation {
        let EdgeJudgingTarget::Branch(target) = snapshot.judging_target(reservation_id) else {
            return MergeConfirmation::Withheld;
        };
        match self.confirmation(objects, &target) {
            TargetConfirmation::LocalOnly => {
                self.local_only.insert(target);
                MergeConfirmation::Confirmed
            },
            TargetConfirmation::Confirmed => MergeConfirmation::Confirmed,
            TargetConfirmation::AwaitsRead => {
                self.awaiting
                    .entry(target)
                    .or_default()
                    .insert(reservation_id);
                MergeConfirmation::Withheld
            },
        }
    }

    /// Record that a release ended this reservation, so that the answer names a branch that has no
    /// upstream.
    pub(crate) fn record_release(
        &mut self,
        objects: &OperationObjectReader,
        snapshot: &RepositorySnapshot,
        reservation_id: ReservationId,
    ) {
        if let EdgeJudgingTarget::Branch(target) = snapshot.judging_target(reservation_id)
            && matches!(
                self.confirmation(objects, &target),
                TargetConfirmation::LocalOnly
            )
        {
            self.local_only.insert(target);
        }
    }

    /// Whether only a read of the remote can confirm a merge into this branch.
    pub(crate) fn awaits_read(
        &self,
        objects: &OperationObjectReader,
        target: &IntegrationTarget,
    ) -> bool {
        matches!(
            self.confirmation(objects, target),
            TargetConfirmation::AwaitsRead
        )
    }

    fn confirmation(
        &self,
        objects: &OperationObjectReader,
        target: &IntegrationTarget,
    ) -> TargetConfirmation {
        match IntegrationProofRef::resolve(objects, target.short_name()) {
            Ok(IntegrationProofRef::LocalOnly(_)) => TargetConfirmation::LocalOnly,
            Ok(proof) if !proof.is_remote() => TargetConfirmation::Confirmed,
            Ok(_) | Err(_) if self.read.contains(target) => TargetConfirmation::Confirmed,
            Ok(_) | Err(_) => TargetConfirmation::AwaitsRead,
        }
    }

    /// Whether this reservation looks merged locally but stays open.
    pub(crate) fn withholds(&self, reservation_id: ReservationId) -> bool {
        self.awaiting
            .values()
            .any(|reservations| reservations.contains(&reservation_id))
    }

    /// Read every awaited branch once.
    /// The reads run together and share the deadline of this command.
    pub(crate) fn read_awaited(&mut self, repository_root: &Path) -> UpstreamReadOutcome {
        if self.awaiting.is_empty() {
            return UpstreamReadOutcome::Unchanged;
        }
        let deadline = self.deadline();
        let answers = thread::scope(|scope| {
            let mut reads = Vec::with_capacity(self.awaiting.len());
            for target in self.awaiting.keys() {
                reads.push(scope.spawn(move || read_upstream(repository_root, target, deadline)));
            }
            reads
                .into_iter()
                .map(|read| {
                    read.join()
                        .unwrap_or_else(|payload| panic::resume_unwind(payload))
                })
                .collect::<Vec<_>>()
        });
        let mut outcome = UpstreamReadOutcome::Unchanged;
        for answer in answers {
            match answer {
                Ok(target) => {
                    self.read.insert(target);
                    outcome = UpstreamReadOutcome::Updated;
                },
                Err(unread) => self.unread.push(unread),
            }
        }
        outcome
    }

    /// Read one branch, unless this command already failed to read it.
    pub(crate) fn read_target(
        &mut self,
        repository_root: &Path,
        target: &IntegrationTarget,
    ) -> Result<(), UnreadTargetUpstream> {
        if let Some(unread) = self.unread.iter().find(|unread| unread.target == *target) {
            return Err(unread.clone());
        }
        let deadline = self.deadline();
        self.read
            .insert(read_upstream(repository_root, target, deadline)?);
        Ok(())
    }

    fn deadline(&mut self) -> RemoteReadDeadline {
        *self.deadline.get_or_insert_with(RemoteReadDeadline::start)
    }

    /// The failed read that keeps this merged reservation open.
    pub(crate) fn unread_for(
        &self,
        reservation_id: ReservationId,
    ) -> Option<&UnreadTargetUpstream> {
        self.unread.iter().find(|unread| {
            self.awaiting
                .get(&unread.target)
                .is_some_and(|reservations| reservations.contains(&reservation_id))
        })
    }

    /// One line for each failed read and for each branch that has no upstream.
    pub(crate) fn notices(&self) -> Vec<String> {
        self.unread
            .iter()
            .map(|unread| {
                format!(
                    "{unread} {}",
                    unread.board_step(self.awaiting.get(&unread.target))
                )
            })
            .chain(self.local_only.iter().map(|target| {
                format!(
                    "Branch {} has no upstream. cargo-berth compared with the local branch only.",
                    target.short_name()
                )
            }))
            .collect()
    }
}

fn read_upstream(
    repository_root: &Path,
    target: &IntegrationTarget,
    deadline: RemoteReadDeadline,
) -> Result<IntegrationTarget, UnreadTargetUpstream> {
    let unread = |remote, reason| UnreadTargetUpstream {
        target: target.clone(),
        remote,
        reason,
    };
    if env::var_os(NO_REMOTE_READ_ENVIRONMENT).is_some_and(|value| value == "1") {
        return Err(unread(None, UnreadTargetReason::ReadsDisabled));
    }
    git::fetch_upstream(repository_root, target.short_name(), deadline)
        .map(|()| target.clone())
        .map_err(|error| {
            let failed = |error: GitError| UnreadTargetReason::RemoteFailed {
                detail: error.to_string(),
            };
            match error {
                UpstreamFetchError::UnknownRemote(error) => unread(None, failed(error)),
                UpstreamFetchError::BranchMissing { remote } => {
                    unread(Some(remote), UnreadTargetReason::BranchMissing)
                },
                UpstreamFetchError::Unanswered { remote, error } => {
                    unread(Some(remote), failed(error))
                },
            }
        })
}

/// State why a reservation still blocks when only its remote can prove the merge.
///
/// The local copy of the remote branch judges each reservation. This text separates a merge that
/// the copy does not have from work that has no merge. It makes no network read.
pub(crate) fn unconfirmed_merge(
    objects: &OperationObjectReader,
    snapshot: &RepositorySnapshot,
    reservation: &Reservation,
) -> Option<String> {
    let id = reservation.id();
    let target = snapshot.recorded_target(id);
    let branch = target.short_name();
    let RemoteBranchCopy {
        name: copy,
        remote,
        fetch_command,
    } = RemoteBranchCopy::of(objects, branch).ok()??;
    let proof = IntegrationProofRef::resolve(objects, branch).ok()?;
    let Ok(copied) = proof.commit(objects) else {
        return Some(format!(
            "Reservation {id}: a merge into {branch} is not confirmed, because this repository has no copy of {copy}. Run `{fetch_command}`, then try again."
        ));
    };
    let work = match reservation.evidence_state().ok()? {
        ReservationEvidenceState::Outstanding { protected_tip, .. } => {
            protected_tip.as_ref().clone()
        },
        _ => match &snapshot.reservation(id).ok()?.worktree_head {
            WorktreeHead::Resolved(head) => reservation
                .left_branch_tip(reservation.merge_extent(), objects.root(), head)
                .ok()?
                .unwrap_or_else(|| head.clone()),
            WorktreeHead::Unavailable => return None,
        },
    };
    let local = git::branch_object_id(objects, branch).ok()?;
    let contains_work = |tip| {
        matches!(
            git::reachability(objects.root(), &work, tip),
            Ok(Reachability::Ancestor)
        )
    };
    (contains_work(&local) && !contains_work(&copied)).then(|| {
        format!(
            "Reservation {id}: the local branch {branch} contains this work, but {copy} is not confirmed to contain it. Push {branch}. If {remote} already has the merge, run `{fetch_command}`. Then try again."
        )
    })
}
