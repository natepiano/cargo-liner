//! The upstream reads that must confirm a merge before its reservation ends.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::panic;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use crate::edge::EdgeJudgingTarget;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::GitError;
use crate::git::IntegrationProofRef;
use crate::git::OperationObjectReader;
use crate::ids::ReservationId;
use crate::ledger::IntegrationTarget;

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
    unread:     Vec<TargetUpstreamReadError>,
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

/// One target branch whose remote gave no usable answer.
#[derive(Clone, Debug)]
pub(crate) struct TargetUpstreamReadError {
    target: IntegrationTarget,
    source: Arc<GitError>,
}

impl Display for TargetUpstreamReadError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Cannot read the branch {} from GitHub.",
            self.target.short_name()
        )
    }
}

impl Error for TargetUpstreamReadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> { Some(self.source.as_ref()) }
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
    /// The reads run together, so a silent remote costs one Git deadline and not one per branch.
    pub(crate) fn read_awaited(&mut self, repository_root: &Path) -> UpstreamReadOutcome {
        let answers = thread::scope(|scope| {
            let mut reads = Vec::with_capacity(self.awaiting.len());
            for target in self.awaiting.keys() {
                reads.push(scope.spawn(move || read_upstream(repository_root, target)));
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
    ) -> Result<(), TargetUpstreamReadError> {
        if let Some(unread) = self.unread.iter().find(|unread| unread.target == *target) {
            return Err(unread.clone());
        }
        self.read.insert(read_upstream(repository_root, target)?);
        Ok(())
    }

    /// The failed read that keeps this merged reservation open.
    pub(crate) fn unread_for(
        &self,
        reservation_id: ReservationId,
    ) -> Option<&TargetUpstreamReadError> {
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
            .map(|unread| format!("{unread} Merged reservations on it stay open for now."))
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
) -> Result<IntegrationTarget, TargetUpstreamReadError> {
    git::fetch_upstream(repository_root, target.short_name())
        .map(|()| target.clone())
        .map_err(|error| TargetUpstreamReadError {
            target: target.clone(),
            source: Arc::new(error),
        })
}
