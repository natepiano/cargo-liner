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
use crate::edge::TargetObservation;
use crate::gate_timing::GateStep;
use crate::git;
use crate::git::GitError;
use crate::git::IntegrationProofRef;
use crate::git::OperationObjectReader;
use crate::git::RemoteReadDeadline;
use crate::git::UpstreamFetchError;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::IntegrationTarget;
use crate::pass_times::BeforeRead;
use crate::pass_times::PassTimes;
use crate::pass_times::UpdatedTarget;
use crate::reservation;

/// Whether a caller may read target branches from their remotes.
#[derive(Clone, Copy)]
pub(crate) enum TargetUpstreamReads {
    /// Read each branch that a merged reservation needs, once, outside the journal lock.
    Allowed,
    /// Make no network read; a later command ends the merged reservations.
    Deferred,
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

/// How far this pass can trust the ref that judges a merge into one branch.
enum TargetConfirmation {
    /// The branch has no upstream, so its local ref is the only answer.
    LocalOnly,
    /// The branch follows a local ref, or this pass read its upstream.
    Confirmed,
    /// Only the remote can confirm a merge.
    AwaitsRead,
}

/// Why this pass did not read a target branch from its remote.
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

/// One target branch that this pass did not read from its remote.
#[derive(Clone, Debug)]
pub(crate) struct UnreadTargetUpstream {
    pub(crate) target: IntegrationTarget,
    /// What the user reads first. It names the remote when Git named one.
    statement:         String,
    pub(crate) reason: UnreadTargetReason,
}

impl UnreadTargetUpstream {
    /// The caller permits no remote read.
    fn reads_disabled(target: &IntegrationTarget) -> Self {
        let branch = target.short_name();
        let statement = format!(
            "The merge into the branch {branch} is not confirmed, because {NO_REMOTE_READ_ENVIRONMENT}=1 permits no remote read."
        );
        Self {
            target: target.clone(),
            statement,
            reason: UnreadTargetReason::ReadsDisabled,
        }
    }

    /// The read started, and it gave no commit.
    fn failed_fetch(target: &IntegrationTarget, error: UpstreamFetchError) -> Self {
        let branch = target.short_name();
        let (statement, reason) = match error {
            UpstreamFetchError::UnknownRemote(error) => (
                format!("Cannot read the branch {branch} from its remote."),
                UnreadTargetReason::RemoteFailed {
                    detail: error.to_string(),
                },
            ),
            UpstreamFetchError::BranchMissing { remote } => (
                format!("No branch {branch} exists on {remote}."),
                UnreadTargetReason::BranchMissing,
            ),
            UpstreamFetchError::Unanswered { remote, error } => (
                format!("Cannot read the branch {branch} from {remote}."),
                UnreadTargetReason::RemoteFailed {
                    detail: error.to_string(),
                },
            ),
        };
        Self {
            target: target.clone(),
            statement,
            reason,
        }
    }

    /// The next step for one reservation that waits for this branch.
    pub(crate) fn release_step(&self, reservation_id: ReservationId) -> String {
        match &self.reason {
            UnreadTargetReason::RemoteFailed { detail } => format!(
                "When Git can read the remote, run `cargo-berth release {reservation_id}` again. Cause: {detail}"
            ),
            UnreadTargetReason::BranchMissing => format!(
                "If the work goes to a different branch, run `cargo-berth retarget {reservation_id} --target <branch>`. If the work landed, run `cargo-berth resolve {reservation_id} --integrated-as <commit>`."
            ),
            UnreadTargetReason::ReadsDisabled => format!(
                "To confirm the merge, run `cargo-berth release {reservation_id}` without that variable."
            ),
        }
    }

    /// Give the recovery commands for the reservations that still wait.
    fn board_step(&self, branch: &str, waiting: impl Iterator<Item = ReservationId>) -> String {
        let open = format!("Merged reservations on {branch} stay open for now.");
        match &self.reason {
            UnreadTargetReason::RemoteFailed { .. } => {
                format!("{open} When Git can read the remote, run `cargo-berth board`.")
            },
            UnreadTargetReason::BranchMissing => waiting.fold(open, |mut text, id| {
                text.push(' ');
                text.push_str(&self.release_step(id));
                text
            }),
            UnreadTargetReason::ReadsDisabled => format!(
                "{open} To confirm the merge, run `cargo-berth board` without that variable."
            ),
        }
    }
}

impl Display for UnreadTargetUpstream {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.statement)
    }
}

/// The release transaction supplies its last observation with the request.
#[derive(Debug)]
pub(crate) struct ReleaseRead {
    pub(crate) target: IntegrationTarget,
    before:            BeforeRead,
}

/// What one pass knows about the upstreams that its merged reservations depend on.
///
/// Here, a pass is one call of `reconcile_with_open_ledger` and the `read_target` call that can
/// follow it. `for_next_pass` keeps the reads and the deadline when that call reconciles again.
#[derive(Clone, Default)]
pub(crate) struct TargetUpstreams {
    /// Branches that this pass read from their remotes.
    read:       BTreeMap<IntegrationTarget, UpdatedTarget>,
    /// Merged reservations that stay open, because nothing confirmed their branch.
    awaiting:   BTreeMap<IntegrationTarget, BTreeSet<ReservationId>>,
    /// Branches with no upstream whose local ref ended a reservation.
    local_only: BTreeSet<IntegrationTarget>,
    /// Failed reads of this pass.
    unread:     Vec<UnreadTargetUpstream>,
    /// The first remote read sets the deadline for all remote reads in this pass.
    deadline:   Option<RemoteReadDeadline>,
}

impl TargetUpstreams {
    /// Keep the reservations that still need a failed read. The next pass checks the other branches
    /// again.
    pub(crate) fn for_next_pass(&self) -> Self {
        Self {
            // Only the requesting pass compares the two observations.
            read:       self
                .read
                .keys()
                .map(|target| (target.clone(), UpdatedTarget::default()))
                .collect(),
            awaiting:   self
                .unread
                .iter()
                .filter_map(|failure| {
                    self.awaiting
                        .get_key_value(&failure.target)
                        .map(|(branch, reservations)| (branch.clone(), reservations.clone()))
                })
                .collect(),
            local_only: self.local_only.clone(),
            unread:     self.unread.clone(),
            deadline:   self.deadline,
        }
    }

    /// Let a merged reservation end when its branch is local or this pass read its upstream.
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

    /// Use the proof from the release transaction that requests the read.
    pub(crate) fn release_read(
        &self,
        objects: &OperationObjectReader,
        target: &IntegrationTarget,
        tip: Option<&GitObjectId>,
    ) -> Option<ReleaseRead> {
        let TargetConfirmation::AwaitsRead = self.confirmation(objects, target) else {
            return None;
        };
        Some(ReleaseRead {
            target: target.clone(),
            before: BeforeRead::observed(objects, target, tip),
        })
    }

    fn confirmation(
        &self,
        objects: &OperationObjectReader,
        target: &IntegrationTarget,
    ) -> TargetConfirmation {
        match IntegrationProofRef::resolve(objects, target.short_name()) {
            Ok(IntegrationProofRef::LocalOnly(_)) => TargetConfirmation::LocalOnly,
            Ok(proof) if !proof.is_remote() => TargetConfirmation::Confirmed,
            Ok(_) | Err(_) if self.read.contains_key(target) => TargetConfirmation::Confirmed,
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
    /// The reads run together and share the deadline of this pass.
    pub(crate) fn read_awaited(
        &mut self,
        repository_root: &Path,
        before: impl Fn(&IntegrationTarget) -> BeforeRead,
    ) -> UpstreamReadOutcome {
        if self.awaiting.is_empty() {
            return UpstreamReadOutcome::Unchanged;
        }
        let _step = GateStep::RemoteRead.enter();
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
            match self.record_read(answer, &before) {
                Ok(()) => outcome = UpstreamReadOutcome::Updated,
                Err(unread) => self.unread.push(unread),
            }
        }
        outcome
    }

    fn record_read(
        &mut self,
        answer: Result<IntegrationTarget, UnreadTargetUpstream>,
        before: impl FnOnce(&IntegrationTarget) -> BeforeRead,
    ) -> Result<(), UnreadTargetUpstream> {
        let target = answer.inspect_err(|failure| {
            if !matches!(failure.reason, UnreadTargetReason::ReadsDisabled) {
                PassTimes::failed_read();
            }
        })?;
        let observation = UpdatedTarget::record(before(&target));
        self.read.insert(target, observation);
        Ok(())
    }

    pub(crate) fn compare_awaited(
        &self,
        objects: &OperationObjectReader,
        after: &RepositorySnapshot,
    ) {
        for (target, read) in &self.read {
            if let Some(TargetObservation::Resolved(commit)) = after.targets().get(target) {
                read.compare(objects, target, commit);
            }
        }
    }

    /// Compare the first available proof even when a later release check rejects it.
    pub(crate) fn current_trunk(
        &self,
        objects: &OperationObjectReader,
        target: &IntegrationTarget,
    ) -> Result<GitObjectId, GitError> {
        reservation::current_trunk(objects, target.short_name()).inspect(|commit| {
            if let Some(read) = self.read.get(target) {
                read.compare(objects, target, commit);
            }
        })
    }

    /// Read one branch, unless this pass already failed to read it.
    pub(crate) fn read_target(
        &mut self,
        repository_root: &Path,
        request: ReleaseRead,
    ) -> Result<(), UnreadTargetUpstream> {
        if let Some(unread) = self
            .unread
            .iter()
            .find(|unread| unread.target == request.target)
        {
            return Err(unread.clone());
        }
        let _step = GateStep::RemoteRead.enter();
        let deadline = self.deadline();
        self.record_read(
            read_upstream(repository_root, &request.target, deadline),
            |_| request.before,
        )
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
        self.unread_notices().chain(self.local_notices()).collect()
    }

    fn waiting_on(&self, target: &IntegrationTarget) -> impl Iterator<Item = ReservationId> {
        self.awaiting.get(target).into_iter().flatten().copied()
    }

    fn unread_notice(&self, unread: &UnreadTargetUpstream) -> String {
        let step = unread.board_step("it", self.waiting_on(&unread.target));
        match &unread.reason {
            UnreadTargetReason::RemoteFailed { detail } => {
                format!("{unread} {step} Cause: {detail}")
            },
            _ => format!("{unread} {step}"),
        }
    }

    pub(crate) fn unread_notices(&self) -> impl Iterator<Item = String> {
        self.unread.iter().map(|unread| self.unread_notice(unread))
    }

    /// The answer explains this failure. Other reservations still need their own commands.
    pub(crate) fn remaining_unread_notices(
        &self,
        target: &IntegrationTarget,
        reservation_id: ReservationId,
    ) -> Vec<String> {
        let mut notices = Vec::new();
        for unread in &self.unread {
            if &unread.target == target {
                let mut others = self
                    .waiting_on(target)
                    .filter(|id| *id != reservation_id)
                    .peekable();
                if others.peek().is_some() {
                    notices.push(unread.board_step(target.short_name(), others));
                }
            } else {
                notices.push(self.unread_notice(unread));
            }
        }
        notices
    }

    /// Name the local branches that supplied the proof for a release.
    pub(crate) fn local_notices(&self) -> impl Iterator<Item = String> {
        self.local_only.iter().map(|target| {
            format!(
                "Branch {} has no upstream. cargo-berth compared with the local branch only.",
                target.short_name()
            )
        })
    }
}

/// Whether the caller permits no remote read.
pub(crate) fn remote_reads_disabled() -> bool {
    env::var_os(NO_REMOTE_READ_ENVIRONMENT).is_some_and(|value| value == "1")
}

fn read_upstream(
    repository_root: &Path,
    target: &IntegrationTarget,
    deadline: RemoteReadDeadline,
) -> Result<IntegrationTarget, UnreadTargetUpstream> {
    if remote_reads_disabled() {
        return Err(UnreadTargetUpstream::reads_disabled(target));
    }
    git::fetch_upstream(repository_root, target.short_name(), deadline)
        .map(|()| target.clone())
        .map_err(|error| UnreadTargetUpstream::failed_fetch(target, error))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::error::Error;
    use std::net::TcpListener;
    use std::time::Duration;
    use std::time::Instant;

    use tempfile::tempdir;

    use super::BeforeRead;
    use super::TargetUpstreams;
    use super::UnreadTargetReason;
    use super::UnreadTargetUpstream;
    use super::UpstreamReadOutcome;
    use crate::fixtures;
    use crate::fixtures::GitDriver;
    use crate::fixtures::OptionalLocks;
    use crate::git::RemoteReadDeadline;
    use crate::ids::ReservationId;
    use crate::ledger::IntegrationTarget;
    use crate::output::OutputEnvelope;
    use crate::output::ReleasePassNotices;

    /// The repository of this test has no hooks, so no hook uses the executable.
    const GIT: GitDriver = GitDriver {
        executable:          "cargo-berth",
        optional_locks:      OptionalLocks::Refused,
        cleared_environment: &[],
    };

    #[test]
    fn a_shared_read_failure_gives_both_recovery_commands_once() -> Result<(), Box<dyn Error>> {
        let target = IntegrationTarget::from_branch_argument("main")?;
        let requested = ReservationId::new();
        let other = ReservationId::new();
        for reason in [
            UnreadTargetReason::RemoteFailed {
                detail: "connection lost".to_owned(),
            },
            UnreadTargetReason::ReadsDisabled,
            UnreadTargetReason::BranchMissing,
        ] {
            let unread = UnreadTargetUpstream {
                target: target.clone(),
                statement: "Cannot read main.".to_owned(),
                reason,
            };
            let mut upstreams = TargetUpstreams::default();
            upstreams
                .awaiting
                .insert(target.clone(), BTreeSet::from([other, requested]));
            upstreams.unread.push(unread.clone());
            let answer = OutputEnvelope::release_target_unread(requested, unread.clone());
            let notices = ReleasePassNotices::Complete {
                unread_targets: answer.unread_target_notices(&upstreams),
                local_only:     Vec::new(),
                kept_work:      Vec::new(),
            };
            let answer =
                serde_json::to_value(notices.publish(ReleasePassNotices::Incomplete, answer))?;
            let message = answer["message"]
                .as_str()
                .ok_or("missing release message")?;
            let once = |text: &str| assert_eq!(message.matches(text).count(), 1, "{message}");
            once(&unread.statement);
            once("Merged reservations on main stay open");
            match unread.reason {
                UnreadTargetReason::BranchMissing => {
                    for id in [requested, other] {
                        once(&format!("cargo-berth retarget {id}"));
                        once(&format!("cargo-berth resolve {id}"));
                    }
                },
                UnreadTargetReason::RemoteFailed { .. } | UnreadTargetReason::ReadsDisabled => {
                    once(&format!("cargo-berth release {requested}"));
                    once("cargo-berth board");
                    if let UnreadTargetReason::RemoteFailed { detail } = &unread.reason {
                        once(detail);
                    }
                },
            }
        }
        Ok(())
    }

    #[test]
    fn a_silent_remote_leaves_a_merge_unread_at_the_deadline() -> Result<(), Box<dyn Error>> {
        let silent = TcpListener::bind("127.0.0.1:0")?;
        let port = silent.local_addr()?.port();
        let url = format!("git://127.0.0.1:{port}/repository");
        let root = tempdir()?;
        fixtures::build_scratch_repository(root.path(), GIT);
        for arguments in [
            ["config", "remote.origin.url", url.as_str()],
            ["config", "branch.main.remote", "origin"],
            ["config", "branch.main.merge", "refs/heads/main"],
        ] {
            GIT.run(root.path(), arguments);
        }
        let id = ReservationId::new();
        let target = IntegrationTarget::from_branch_argument("main")?;
        let started = Instant::now();
        let mut upstreams = TargetUpstreams {
            deadline: Some(RemoteReadDeadline::after(Duration::from_millis(100))),
            ..TargetUpstreams::default()
        };
        upstreams.awaiting.insert(target, BTreeSet::from([id]));

        assert!(matches!(
            upstreams.read_awaited(root.path(), |_| BeforeRead::Unknown),
            UpstreamReadOutcome::Unchanged
        ));
        assert!(started.elapsed() < Duration::from_millis(900));
        let unread = upstreams.unread_for(id).ok_or("the read must fail")?;
        assert_eq!(
            unread.to_string(),
            "Cannot read the branch main from origin."
        );
        assert!(matches!(
            unread.reason,
            UnreadTargetReason::RemoteFailed { .. }
        ));
        Ok(())
    }
}
