//! Typed worktree liveness derived from git's porcelain registry and opaque identity.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::error::Error;
#[cfg(unix)]
use std::ffi::OsStr;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::path::PathBuf;
use std::str::Utf8Error;
#[cfg(not(unix))]
use std::string::FromUtf8Error;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::constants::BRANCH_FIELD_PREFIX;
use super::constants::HEAD_FIELD_PREFIX;
use super::constants::LOCKED_FIELD;
use super::constants::PRUNABLE_FIELD;
use super::constants::WORKTREE_FIELD_PREFIX;
use super::identity;
use super::identity::RecordedWorktreeOwner;
use super::identity::RegisteredWorktreeBacklink;
use super::identity::RegisteredWorktreeIdentity;
use super::identity::RegisteredWorktreeOwnerObservation;
use super::identity::ValidatedWorktreeOwner;
use crate::git;
use crate::git::GitError;
use crate::git::HeadAttachment;
use crate::git::ObservedWorktreeHead;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::git::WorktreeHeadComparison;
use crate::ids::CoordinationRunId;
use crate::ids::GitObjectId;
use crate::ids::InvalidGitObjectId;
use crate::ids::RepoInstanceId;
use crate::ids::WorktreeId;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::CheckoutRepairs;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::FullRefName;
use crate::ledger::LedgerError;
use crate::ledger::RegisteredWorktreeAvailability;
#[cfg(test)]
use crate::ledger::Registration;
use crate::ledger::ResolvedCheckout;
use crate::ledger::WorktreeContext;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::phase_boundary;

/// Whether the worktree that owns a retained reservation can be validated now.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorktreeLiveness {
    /// Git and the opaque identity validate the recorded holder.
    Live,
    /// Git deliberately retains a locked registration whose path may be absent.
    Unavailable,
    /// Git still has a prunable registration for a missing worktree path.
    OrphanCandidate,
    /// Git pruned the registration and the recorded path can be recycled.
    Orphaned,
    /// Available evidence could not establish the holder's identity.
    Unknown,
}

/// Whether the registry proves that a previous holder identity is absent.
pub(crate) enum HolderIdentityPresence {
    /// A registered checkout still has the previous holder identity.
    Live,
    /// Every readable registration has a different identity.
    Absent,
    /// A retained registration cannot establish its identity.
    Unverifiable,
}

/// Release and rehome need the reasons from the same observation as the decision.
pub(crate) enum ReservationHolderPresence {
    Live,
    Absent,
    Unverifiable(String),
}

/// The holder commit included in the one repository worktree-list observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum WorktreeHead {
    /// Git reported this full commit for the registered holder.
    Resolved(GitObjectId),
    /// No verified HEAD is available. Git can report zeros without a branch or detached marker.
    Unavailable,
}

/// Whether reconciliation must update the recorded root for an otherwise live holder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum WorktreeRelocation {
    /// The recorded root remains current or the holder is not live.
    Unchanged,
    /// The same opaque holder moved to this canonical root.
    Relocated { current_root: CanonicalWorktreeRoot },
}

/// One liveness conclusion and its possible same-identity relocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorktreeLivenessObservation {
    /// The holder state that determines whether scopes and edges remain retained.
    pub(crate) liveness:   WorktreeLiveness,
    /// A root update that is valid only because opaque identity validation succeeded.
    pub(crate) relocation: WorktreeRelocation,
    /// The commit reported for the same registered holder.
    pub(crate) head:       WorktreeHead,
}

/// Worktrees from one registry read.
pub(crate) struct WorktreeRegistry {
    registrations: Vec<WorktreeRegistration>,
}

/// A registered checkout's eligibility for initial reservation enrollment.
pub(crate) enum WorktreeEnrollmentCandidate {
    /// A live or locked checkout whose administrative context is available.
    Eligible(WorktreeContext),
    /// A retained registration whose checkout cannot be observed.
    Unavailable { root: PathBuf },
}

struct WorktreeRegistration {
    root:       PathBuf,
    state:      WorktreeRegistrationState,
    head:       WorktreeHead,
    attachment: WorktreeBranchAttachment,
    location:   RegisteredWorktreeLocation,
}

/// The branch attachment reported for a registered checkout.
#[derive(Clone)]
enum WorktreeBranchAttachment {
    Attached(FullRefName),
    Detached,
    UnreadableHead,
    Unreported,
}

enum RegisteredWorktreeLocation {
    Discovered {
        context:  WorktreeContext,
        identity: RegisteredWorktreeIdentity,
        backlink: RegisteredWorktreeBacklink,
    },
    Unavailable,
}

/// One worktree context and identity observed for marker retention in this pass.
pub(crate) struct WorktreeMarkerSweepContext {
    head:       WorktreeHead,
    attachment: WorktreeBranchAttachment,
    context:    WorktreeContext,
    identity:   RegisteredWorktreeIdentity,
}

pub(crate) enum CheckoutRecovery<'a> {
    Candidate(&'a WorktreeMarkerSweepContext),
    NoCandidate,
}

impl WorktreeMarkerSweepContext {
    #[cfg(test)]
    pub(crate) const fn for_main_test(context: WorktreeContext, id: WorktreeId) -> Self {
        Self {
            context,
            attachment: WorktreeBranchAttachment::Unreported,
            head: WorktreeHead::Unavailable,
            identity: RegisteredWorktreeIdentity::Resolved(id, Registration::Main),
        }
    }

    pub(crate) fn recovery_candidate<'a>(
        all: &'a [Self],
        reservation: &Reservation,
    ) -> CheckoutRecovery<'a> {
        if all
            .iter()
            .filter_map(Self::resolved_checkout)
            .any(|c| c.id == reservation.actor().worktree)
        {
            return CheckoutRecovery::NoCandidate;
        }
        let root: &Path = reservation.worktree_root().as_ref();
        let tip = match reservation.lifecycle() {
            ReservationLifecycle::Outstanding { protected_tip } => protected_tip.as_ref(),
            ReservationLifecycle::Active => phase_boundary::recorded_claim_tip(reservation),
            ReservationLifecycle::Released { .. } => return CheckoutRecovery::NoCandidate,
        };
        let mut fallback = CheckoutRecovery::NoCandidate;
        for item in all {
            let branch_matches = matches!(
                (&item.attachment, reservation.head_snapshot()),
                (WorktreeBranchAttachment::Attached(branch), ClaimHeadSnapshot::Branch { full_ref, .. })
                    if branch == full_ref
            );
            let path_matches = item.context.repository_root() == root;
            if !branch_matches
                && !path_matches
                && item.context.administrative_locator() != reservation.worktree_locator()
            {
                continue;
            }
            let WorktreeHead::Resolved(head) = &item.head else {
                continue;
            };
            // The ancestry check compares equal commits before it starts Git.
            if !matches!(
                git::reachability(item.context.repository_root(), tip, head),
                Ok(Reachability::Ancestor)
            ) {
                continue;
            }
            if branch_matches {
                return CheckoutRecovery::Candidate(item);
            }
            if path_matches || matches!(fallback, CheckoutRecovery::NoCandidate) {
                fallback = CheckoutRecovery::Candidate(item);
            }
        }
        fallback
    }

    pub(crate) fn recovery_message(&self, reservation: &Reservation) -> String {
        let root: &Path = reservation.worktree_root().as_ref();
        let path = self.context.repository_root().display();
        let location = self.resolved_checkout().map_or_else(
            || format!("the checkout at {path}"),
            |checkout| format!("checkout {} at {path}", checkout.id),
        );
        let id = reservation.id();
        let old = reservation.actor().worktree;
        let root = root.display();
        format!(
            "The holder of open reservation {id} has no checkout. The old checkout was {old} at {root}. A copy or restore can leave the new checkout without its own identity. Verify that {location} contains the work of this reservation, also the work without a commit. If it does, run `cargo-berth resolve {id} --recovered` there. If it does not, restore the old checkout."
        )
    }

    pub(crate) fn administrative_directory(&self) -> &Path {
        self.context.administrative_directory()
    }

    pub(crate) const fn resolved_checkout(&self) -> Option<ResolvedCheckout<'_>> {
        match self.identity {
            RegisteredWorktreeIdentity::Resolved(id, registration) => Some(ResolvedCheckout {
                context: &self.context,
                id,
                registration,
            }),
            RegisteredWorktreeIdentity::Missing(_) | RegisteredWorktreeIdentity::Unavailable => {
                None
            },
        }
    }

    /// Sweep a marker against the active holders from the same reconciliation snapshot.
    pub(crate) fn sweep_coordination_run_marker(
        &self,
        repairs: &mut CheckoutRepairs,
        is_active: impl Fn(WorktreeId, CoordinationRunId) -> bool,
    ) {
        let directory = self.administrative_directory();
        if repairs.blocked.contains(directory) {
            return;
        }
        let (worktree_id, mark) = match self.identity {
            RegisteredWorktreeIdentity::Resolved(id, mark) => (id, mark),
            RegisteredWorktreeIdentity::Missing(saved) => {
                if matches!(RegisteredWorktreeIdentity::observe(&self.context), RegisteredWorktreeIdentity::Missing(now) if now == saved)
                {
                    self.context.sweep_unidentified_git_marker(saved, repairs);
                }
                return;
            },
            RegisteredWorktreeIdentity::Unavailable => return,
        };
        if repairs.duplicates.contains(&worktree_id)
            || mark.verify(directory).is_err()
            || mark.checkout(&self.context).check_directory().is_err()
        {
            return;
        }
        for result in self
            .context
            .sweep_checkout_markers(mark, worktree_id, |run| is_active(worktree_id, run))
        {
            if let Err(error) = result {
                repairs.marker_failure(directory, &error);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum WorktreeRegistrationState {
    Available,
    Locked,
    Prunable,
}

impl WorktreeRegistration {
    /// Compare the identity from the registry read. This does not read a file.
    fn holds_identity(&self, holder: WorktreeId) -> bool {
        self.resolved_identity() == Some(holder)
    }

    /// The identity from the registry read, when the checkout has a valid one.
    const fn resolved_identity(&self) -> Option<WorktreeId> {
        match self.location {
            RegisteredWorktreeLocation::Discovered {
                identity: RegisteredWorktreeIdentity::Resolved(identity, _),
                ..
            } => Some(identity),
            RegisteredWorktreeLocation::Discovered { .. }
            | RegisteredWorktreeLocation::Unavailable => None,
        }
    }

    /// The HEAD from the registry read, when it names a commit.
    fn observed_head(&self) -> Option<ObservedWorktreeHead<'_>> {
        let (
            RegisteredWorktreeLocation::Discovered { context, .. },
            WorktreeHead::Resolved(commit),
        ) = (&self.location, &self.head)
        else {
            return None;
        };
        let attachment = match &self.attachment {
            WorktreeBranchAttachment::Attached(branch) => HeadAttachment::Branch {
                full_ref: branch.clone(),
            },
            WorktreeBranchAttachment::Detached => HeadAttachment::Detached,
            WorktreeBranchAttachment::Unreported | WorktreeBranchAttachment::UnreadableHead => {
                return None;
            },
        };
        Some(ObservedWorktreeHead {
            administrative_directory: context.administrative_directory(),
            commit,
            attachment,
        })
    }

    fn confirm_checkout_removal(&self) -> Result<(), String> {
        match self.root.symlink_metadata() {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("cannot check the checkout folder: {error}")),
            Ok(_) => Err("the checkout path still exists".to_owned()),
        }
    }

    fn holder_presence(
        &self,
        common: &Path,
        lookup: impl FnOnce(&Path) -> Result<PathBuf, String>,
        reservation: &Reservation,
    ) -> ReservationHolderPresence {
        let root = self.root.display();
        let directory;
        let (admin, identity) = match &self.location {
            RegisteredWorktreeLocation::Discovered {
                context, identity, ..
            } => (context.administrative_directory(), *identity),
            RegisteredWorktreeLocation::Unavailable => {
                directory = match lookup(&self.root) {
                    Ok(path) => path,
                    Err(reason) => {
                        return ReservationHolderPresence::Unverifiable(format!(
                            "{reason} (worktree {root}): cannot verify the Git directory."
                        ));
                    },
                };
                let identity = if matches!(self.state, WorktreeRegistrationState::Prunable) {
                    // Git also marks a registration as prunable when it cannot read the checkout's
                    // .git file.
                    if let Err(reason) = self.confirm_checkout_removal() {
                        return ReservationHolderPresence::Unverifiable(format!(
                            "{} (worktree {root}): {reason}.",
                            directory.display()
                        ));
                    }
                    RegisteredWorktreeIdentity::prunable(common, &directory)
                } else {
                    RegisteredWorktreeIdentity::Unavailable
                };
                (directory.as_path(), identity)
            },
        };
        let reason = match identity {
            RegisteredWorktreeIdentity::Resolved(id, _) => {
                if id != reservation.actor().worktree {
                    return ReservationHolderPresence::Absent;
                }
                if !matches!(self.state, WorktreeRegistrationState::Prunable) {
                    return ReservationHolderPresence::Live;
                }
                "the registration retains the recorded holder identity".to_owned()
            },
            RegisteredWorktreeIdentity::Unavailable => {
                "cannot read the cargo-berth identity".to_owned()
            },
            RegisteredWorktreeIdentity::Missing(_) => {
                let holder: &Path = reservation.worktree_root().as_ref();
                if matches!(self.attachment, WorktreeBranchAttachment::UnreadableHead) {
                    "no cargo-berth identity, and its HEAD cannot be read".to_owned()
                } else if self.root == holder {
                    "no cargo-berth identity at the recorded holder path".to_owned()
                } else if let (
                    ClaimHeadSnapshot::Branch { full_ref, .. },
                    WorktreeBranchAttachment::Attached(branch),
                ) = (reservation.head_snapshot(), &self.attachment)
                    && full_ref == branch
                {
                    format!("no cargo-berth identity on the recorded holder branch {branch}")
                } else {
                    return ReservationHolderPresence::Absent;
                }
            },
        };
        let advice = if matches!(identity, RegisteredWorktreeIdentity::Missing(_))
            && matches!(self.location, RegisteredWorktreeLocation::Discovered { .. })
            && self.root.is_dir()
        {
            " Run `cargo-berth board` in this worktree to create the missing identity."
        } else {
            ""
        };
        ReservationHolderPresence::Unverifiable(format!(
            "{} (worktree {root}): {reason}.{advice}",
            admin.display()
        ))
    }
}

impl WorktreeRegistry {
    /// Read and parse the repository's registered worktrees once.
    pub(crate) fn read(snapshot: &RepositorySnapshot) -> Result<Self, WorktreeRegistryError> {
        let worktree_context = snapshot.context();
        let porcelain = snapshot.worktree_list_porcelain()?;
        let mut registry = Self::from_porcelain(
            worktree_context.repository_root(),
            worktree_context.common_git_directory(),
            porcelain,
        )?;
        for registration in &mut registry.registrations {
            if matches!(registration.state, WorktreeRegistrationState::Prunable) {
                continue;
            }
            registration.location = registered_worktree_location(
                &registration.root,
                worktree_context.common_git_directory(),
            )?;
        }
        Ok(registry)
    }

    /// Read only the HEAD of each registered worktree folder.
    pub(crate) fn read_heads(
        snapshot: &RepositorySnapshot,
    ) -> Result<HashMap<PathBuf, WorktreeHead>, WorktreeRegistryError> {
        let porcelain = snapshot.worktree_list_porcelain()?;
        Ok(Self::from_porcelain(
            snapshot.repository_root(),
            snapshot.context().common_git_directory(),
            porcelain,
        )?
        .registrations
        .into_iter()
        .map(|registration| (registration.root, registration.head))
        .collect())
    }

    /// Compare the HEAD of the worktrees of these holders with this registry read.
    ///
    /// The answer is `Moved` when this read has no commit or no branch name for one of them.
    pub(crate) fn compare_holder_heads(
        &self,
        repository: &RepositorySnapshot,
        holders: &HashSet<WorktreeId>,
    ) -> Result<WorktreeHeadComparison, GitError> {
        self.registrations
            .iter()
            .filter(|registration| {
                registration
                    .resolved_identity()
                    .is_some_and(|identity| holders.contains(&identity))
            })
            .map(WorktreeRegistration::observed_head)
            .collect::<Option<Vec<_>>>()
            .map_or(Ok(WorktreeHeadComparison::Moved), |observed| {
                repository.compare_worktree_heads(&observed)
            })
    }

    /// Integration without a checkpoint counts every registration, including one with
    /// `RegisteredWorktreeIdentity::Missing(_)`.
    pub(crate) fn holder_identity_presence(&self, holder: WorktreeId) -> HolderIdentityPresence {
        Self::identity_presence(self.registrations.iter(), holder)
    }

    /// Release, rehome and integration guidance inspect the Git directories of prunable worktrees.
    pub(crate) fn reservation_holder_presence(
        &self,
        common: &Path,
        reservation: &Reservation,
    ) -> ReservationHolderPresence {
        let mut blockers = Vec::new();
        let directories = OnceCell::new();
        for registration in &self.registrations {
            let lookup = |root: &Path| {
                directories
                    .get_or_init(|| git::registration_directory(common, &mut blockers))
                    .lookup(common, root)
            };
            match registration.holder_presence(common, lookup, reservation) {
                ReservationHolderPresence::Live => return ReservationHolderPresence::Live,
                ReservationHolderPresence::Absent => {},
                ReservationHolderPresence::Unverifiable(detail) => blockers.push(detail),
            }
        }
        if blockers.is_empty() {
            ReservationHolderPresence::Absent
        } else {
            ReservationHolderPresence::Unverifiable(blockers.join(" "))
        }
    }

    fn identity_presence<'a>(
        registrations: impl Iterator<Item = &'a WorktreeRegistration>,
        holder: WorktreeId,
    ) -> HolderIdentityPresence {
        let mut presence = HolderIdentityPresence::Absent;
        for registration in registrations {
            match &registration.location {
                RegisteredWorktreeLocation::Discovered {
                    identity: RegisteredWorktreeIdentity::Resolved(identity, _),
                    ..
                } if *identity == holder => return HolderIdentityPresence::Live,
                RegisteredWorktreeLocation::Discovered {
                    identity: RegisteredWorktreeIdentity::Resolved(..),
                    ..
                } => {},
                RegisteredWorktreeLocation::Discovered {
                    identity:
                        RegisteredWorktreeIdentity::Missing(_) | RegisteredWorktreeIdentity::Unavailable,
                    ..
                }
                | RegisteredWorktreeLocation::Unavailable => {
                    presence = HolderIdentityPresence::Unverifiable;
                },
            }
        }
        presence
    }

    /// Enumerate enrollment candidates from the same registry observation.
    pub(crate) fn enrollment_candidates(&self) -> Vec<WorktreeEnrollmentCandidate> {
        self.registrations
            .iter()
            .map(
                |registration| match (&registration.state, &registration.location) {
                    (
                        WorktreeRegistrationState::Available | WorktreeRegistrationState::Locked,
                        RegisteredWorktreeLocation::Discovered { context, .. },
                    ) => WorktreeEnrollmentCandidate::Eligible(context.clone()),
                    _ => WorktreeEnrollmentCandidate::Unavailable {
                        root: registration.root.clone(),
                    },
                },
            )
            .collect()
    }

    pub(crate) fn context_for_branch(&self, branch: &FullRefName) -> Option<&WorktreeContext> {
        self.checkout_for_branch(branch).ok().flatten()
    }

    /// Return the registered path if no checkout for the branch is available.
    pub(crate) fn checkout_for_branch(
        &self,
        branch: &FullRefName,
    ) -> Result<Option<&WorktreeContext>, &Path> {
        let mut result = Ok(None);
        for registration in &self.registrations {
            if let WorktreeBranchAttachment::Attached(attached) = &registration.attachment
                && attached == branch
            {
                if let RegisteredWorktreeLocation::Discovered { context, .. } =
                    &registration.location
                {
                    return Ok(Some(context));
                }
                result = Err(registration.root.as_path());
            }
        }
        result
    }

    /// Classify one recorded holder without treating any absence as abandonment.
    pub(crate) fn classify(
        &self,
        ledger_repository: RepoInstanceId,
        common_git_directory: &Path,
        reservation: &Reservation,
    ) -> WorktreeLivenessObservation {
        let validate = |registration: &WorktreeRegistration| {
            Self::validate_registration(
                ledger_repository,
                common_git_directory,
                reservation,
                registration,
            )
        };
        // A lock changes liveness but preserves the verified HEAD and relocation. It says nothing
        // about the holder when the checkout has a readable identity that is not validated.
        let apply_lock = |registration: &WorktreeRegistration,
                          mut validated: WorktreeLivenessObservation| {
            if matches!(registration.state, WorktreeRegistrationState::Locked)
                && (matches!(validated.liveness, WorktreeLiveness::Live)
                    || registration.resolved_identity().is_none())
            {
                validated.liveness = WorktreeLiveness::Unavailable;
            }
            validated
        };
        if let Some(registration) = self
            .registrations
            .iter()
            .find(|registration| registration.root == reservation.worktree_root().as_ref())
        {
            // A different checkout can use the recorded root after Git moves the holder. A checkout
            // without a valid identity can be the holder itself, so it starts no search.
            let holder = reservation.actor().worktree;
            if registration
                .resolved_identity()
                .is_some_and(|identity| identity != holder)
                && let Some(moved) = self.only_registration_with_identity(holder)
            {
                let validated = validate(moved);
                if matches!(validated.liveness, WorktreeLiveness::Live) {
                    return apply_lock(moved, validated);
                }
            }
            return match registration.state {
                WorktreeRegistrationState::Prunable => {
                    observation(WorktreeLiveness::OrphanCandidate, registration.head.clone())
                },
                WorktreeRegistrationState::Available | WorktreeRegistrationState::Locked => {
                    apply_lock(registration, validate(registration))
                },
            };
        }

        for registration in self.registrations.iter().filter(|registration| {
            matches!(
                registration.state,
                WorktreeRegistrationState::Available | WorktreeRegistrationState::Locked
            )
        }) {
            let validated = validate(registration);
            if matches!(validated.liveness, WorktreeLiveness::Live) {
                return apply_lock(registration, validated);
            }
        }
        observation(WorktreeLiveness::Orphaned, WorktreeHead::Unavailable)
    }

    /// Find the one checkout with this identity. Two checkouts with it do not prove a holder.
    fn only_registration_with_identity(&self, holder: WorktreeId) -> Option<&WorktreeRegistration> {
        let mut registrations = self
            .registrations
            .iter()
            .filter(|registration| registration.holds_identity(holder));
        let registration = registrations.next()?;
        registrations.next().is_none().then_some(registration)
    }

    /// Find a different checkout at the recorded holder path.
    pub(crate) fn replacement_at_holder_path(
        &self,
        common_git_directory: &Path,
        reservation: &Reservation,
    ) -> Option<(WorktreeId, &WorktreeContext)> {
        self.registrations
            .iter()
            .find_map(|registration| match &registration.location {
                RegisteredWorktreeLocation::Discovered {
                    context,
                    identity: RegisteredWorktreeIdentity::Resolved(identity, _),
                    backlink: RegisteredWorktreeBacklink::Matches,
                } if registration.root == reservation.worktree_root().as_ref()
                    && context.common_git_directory() == common_git_directory
                    && *identity != reservation.actor().worktree =>
                {
                    Some((*identity, context))
                },
                _ => None,
            })
    }

    /// Discover contexts whose administrative directories are eligible for marker sweeping.
    pub(crate) fn marker_sweep_contexts(
        &self,
        common_git_directory: &Path,
    ) -> Vec<WorktreeMarkerSweepContext> {
        self.registrations
            .iter()
            .filter(|registration| {
                matches!(
                    registration.state,
                    WorktreeRegistrationState::Available | WorktreeRegistrationState::Locked
                )
            })
            .filter_map(|registration| match &registration.location {
                RegisteredWorktreeLocation::Discovered {
                    context, identity, ..
                } if context.common_git_directory() == common_git_directory => {
                    Some(WorktreeMarkerSweepContext {
                        head:       registration.head.clone(),
                        attachment: registration.attachment.clone(),
                        context:    context.clone(),
                        identity:   *identity,
                    })
                },
                RegisteredWorktreeLocation::Discovered { .. }
                | RegisteredWorktreeLocation::Unavailable => None,
            })
            .collect()
    }

    fn validate_registration(
        ledger_repository: RepoInstanceId,
        common_git_directory: &Path,
        reservation: &Reservation,
        registration: &WorktreeRegistration,
    ) -> WorktreeLivenessObservation {
        let RegisteredWorktreeLocation::Discovered {
            context: candidate,
            identity: candidate_identity,
            backlink: candidate_backlink,
        } = &registration.location
        else {
            return observation(WorktreeLiveness::Unknown, WorktreeHead::Unavailable);
        };
        match identity::validate_same_owner(
            ledger_repository,
            common_git_directory,
            RecordedWorktreeOwner {
                repository: reservation.actor().repository,
                worktree:   reservation.actor().worktree,
                root:       reservation.worktree_root(),
                locator:    reservation.worktree_locator(),
            },
            RegisteredWorktreeOwnerObservation {
                context:  candidate,
                identity: *candidate_identity,
                backlink: *candidate_backlink,
            },
        ) {
            Ok(ValidatedWorktreeOwner::RecordedRoot) => {
                observation(WorktreeLiveness::Live, registration.head.clone())
            },
            Ok(ValidatedWorktreeOwner::Relocated { current_root }) => WorktreeLivenessObservation {
                liveness:   WorktreeLiveness::Live,
                relocation: WorktreeRelocation::Relocated { current_root },
                head:       registration.head.clone(),
            },
            Err(_) => observation(WorktreeLiveness::Unknown, WorktreeHead::Unavailable),
        }
    }

    /// Parse the registered worktrees and correct the HEAD and the branch of each root with two
    /// registrations.
    fn from_porcelain(
        repository_root: &Path,
        common_git_directory: &Path,
        porcelain: &[u8],
    ) -> Result<Self, WorktreeRegistryError> {
        let mut registry = Self::parse(repository_root, porcelain)?;
        read_heads_of_shared_roots(&mut registry.registrations, common_git_directory);
        Ok(registry)
    }

    fn parse(repository_root: &Path, porcelain: &[u8]) -> Result<Self, WorktreeRegistryError> {
        let mut registrations = Vec::new();
        let mut fields = porcelain.split(|byte| *byte == b'\0');
        while let Some(root_field) = fields.next() {
            if root_field.is_empty() {
                continue;
            }
            let root = root_field
                .strip_prefix(WORKTREE_FIELD_PREFIX.as_bytes())
                .ok_or_else(|| WorktreeRegistryError::MissingRoot(repository_root.to_path_buf()))?;
            #[cfg(unix)]
            let root = PathBuf::from(OsStr::from_bytes(root));
            #[cfg(not(unix))]
            let root = String::from_utf8(root.to_vec())
                .map(PathBuf::from)
                .map_err(|error| {
                    WorktreeRegistryError::InvalidPathEncoding(repository_root.to_owned(), error)
                })?;
            let mut state = WorktreeRegistrationState::Available;
            let mut head = WorktreeHead::Unavailable;
            let mut attachment = WorktreeBranchAttachment::Unreported;
            for field in fields.by_ref() {
                if field.is_empty() {
                    break;
                }
                if let Some(head_field) = field.strip_prefix(HEAD_FIELD_PREFIX.as_bytes()) {
                    let head_text = std::str::from_utf8(head_field).map_err(|error| {
                        WorktreeRegistryError::InvalidHeadEncoding(
                            repository_root.to_owned(),
                            error,
                        )
                    })?;
                    head = WorktreeHead::Resolved(head_text.parse().map_err(|error| {
                        WorktreeRegistryError::InvalidHead(repository_root.to_owned(), error)
                    })?);
                } else if let Some(branch) = field.strip_prefix(BRANCH_FIELD_PREFIX.as_bytes()) {
                    attachment = std::str::from_utf8(branch)
                        .ok()
                        .and_then(|branch| branch.parse().ok())
                        .map_or(
                            WorktreeBranchAttachment::Unreported,
                            WorktreeBranchAttachment::Attached,
                        );
                } else if field == b"detached" {
                    attachment = WorktreeBranchAttachment::Detached;
                } else if field.starts_with(LOCKED_FIELD.as_bytes()) {
                    state = WorktreeRegistrationState::Locked;
                } else if field.starts_with(PRUNABLE_FIELD.as_bytes())
                    && !matches!(state, WorktreeRegistrationState::Locked)
                {
                    state = WorktreeRegistrationState::Prunable;
                }
            }
            let head = registered_head(head, &mut attachment);
            registrations.push(WorktreeRegistration {
                root,
                state,
                head,
                attachment,
                location: RegisteredWorktreeLocation::Unavailable,
            });
        }
        Ok(Self { registrations })
    }
}

/// The commit and the branch of the checkout at a registered root.
struct CheckoutHead {
    head:       WorktreeHead,
    attachment: WorktreeBranchAttachment,
}

impl CheckoutHead {
    fn read(root: &Path, common_git_directory: &Path) -> Self {
        // In a folder that is not a checkout, Git reads the HEAD of a repository above the folder.
        let Ok(RegisteredWorktreeAvailability::Readable(context)) =
            WorktreeContext::from_registered_root(root, common_git_directory)
        else {
            return Self {
                head:       WorktreeHead::Unavailable,
                attachment: WorktreeBranchAttachment::Unreported,
            };
        };
        let checkout = RepositorySnapshot::new(context);
        let head_attachment = checkout.head_attachment();
        // A second read of HEAD can find a different branch. The commit thus comes from the branch
        // that the first read names.
        let head = match head_attachment {
            Ok(HeadAttachment::Branch { full_ref }) => {
                checkout.object_reader().commit(full_ref.as_str())
            },
            Ok(HeadAttachment::Detached) | Err(_) => checkout.head_object_id().cloned(),
        };
        Self {
            head:       head.map_or(WorktreeHead::Unavailable, WorktreeHead::Resolved),
            attachment: match head_attachment {
                Ok(HeadAttachment::Branch { full_ref }) => {
                    WorktreeBranchAttachment::Attached(full_ref.clone())
                },
                Ok(HeadAttachment::Detached) => WorktreeBranchAttachment::Detached,
                Err(_) => WorktreeBranchAttachment::UnreadableHead,
            },
        }
    }
}

/// Give each registration that shares its root the HEAD and the branch of the checkout at this
/// root.
///
/// A removal that dies can keep the Git directory of the old checkout while a new checkout uses the
/// root. The list of worktrees does not show which HEAD is the HEAD of the checkout.
fn read_heads_of_shared_roots(
    registrations: &mut [WorktreeRegistration],
    common_git_directory: &Path,
) {
    let mut roots = HashSet::new();
    let mut heads = HashMap::new();
    for registration in &*registrations {
        let root = &registration.root;
        if !roots.insert(root) && !heads.contains_key(root) {
            heads.insert(root.clone(), CheckoutHead::read(root, common_git_directory));
        }
    }
    for registration in registrations {
        if let Some(CheckoutHead { head, attachment }) = heads.get(&registration.root) {
            // A later read can open the checkout and find no identity.
            if matches!(attachment, WorktreeBranchAttachment::Unreported)
                && matches!(
                    registration.attachment,
                    WorktreeBranchAttachment::UnreadableHead
                )
            {
                continue;
            }
            registration.head = head.clone();
            registration.attachment = attachment.clone();
        }
    }
}

fn registered_head(head: WorktreeHead, attachment: &mut WorktreeBranchAttachment) -> WorktreeHead {
    // An unborn branch has a name. A bare worktree has no HEAD field.
    if matches!(attachment, WorktreeBranchAttachment::Unreported)
        && let WorktreeHead::Resolved(id) = &head
        && id.to_string().bytes().all(|byte| byte == b'0')
    {
        *attachment = WorktreeBranchAttachment::UnreadableHead;
        return WorktreeHead::Unavailable;
    }
    head
}

fn registered_worktree_location(
    root: &Path,
    common_git_directory: &Path,
) -> Result<RegisteredWorktreeLocation, WorktreeRegistryError> {
    match WorktreeContext::from_registered_root(root, common_git_directory).map_err(|error| {
        WorktreeRegistryError::InvalidRegisteredWorktreeContext {
            root: root.to_path_buf(),
            error,
        }
    })? {
        RegisteredWorktreeAvailability::Readable(context) => {
            let identity = RegisteredWorktreeIdentity::observe(&context);
            let backlink = RegisteredWorktreeBacklink::observe(&context);
            Ok(RegisteredWorktreeLocation::Discovered {
                context,
                identity,
                backlink,
            })
        },
        RegisteredWorktreeAvailability::Unavailable => Ok(RegisteredWorktreeLocation::Unavailable),
    }
}

const fn observation(
    liveness: WorktreeLiveness,
    head: WorktreeHead,
) -> WorktreeLivenessObservation {
    WorktreeLivenessObservation {
        liveness,
        relocation: WorktreeRelocation::Unchanged,
        head,
    }
}

/// A failure to read or parse git's registered-worktree representation.
#[derive(Debug)]
pub(crate) enum WorktreeRegistryError {
    /// Git could not list registered worktrees.
    Git(GitError),
    /// The isolated registry observer stopped before returning a result.
    ObservationWorkerPanicked(PathBuf),
    /// A readable registered root produced an invalid administrative context.
    InvalidRegisteredWorktreeContext { root: PathBuf, error: LedgerError },
    /// One porcelain record did not begin with its required worktree root.
    MissingRoot(PathBuf),
    /// A porcelain HEAD field was not UTF-8.
    InvalidHeadEncoding(PathBuf, Utf8Error),
    /// A porcelain HEAD field was not a full git object id.
    InvalidHead(PathBuf, InvalidGitObjectId),
    /// A non-Unix platform could not decode git's worktree root representation.
    #[cfg(not(unix))]
    InvalidPathEncoding(PathBuf, FromUtf8Error),
}

impl Display for WorktreeRegistryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git(error) => error.fmt(formatter),
            Self::ObservationWorkerPanicked(root) => {
                write!(
                    formatter,
                    "the worktree registry observer stopped unexpectedly in {}",
                    root.display()
                )
            },
            Self::InvalidRegisteredWorktreeContext { root, error } => {
                write!(
                    formatter,
                    "registered worktree {} produced an invalid context: {error}",
                    root.display()
                )
            },
            Self::MissingRoot(root) => {
                write!(
                    formatter,
                    "the worktree registry lacks a worktree root in {}",
                    root.display()
                )
            },
            Self::InvalidHeadEncoding(root, error) => write!(
                formatter,
                "the worktree registry at {} returned a non-UTF-8 HEAD: {error}",
                root.display()
            ),
            Self::InvalidHead(root, error) => write!(
                formatter,
                "the worktree registry at {} returned an invalid HEAD: {error}",
                root.display()
            ),
            #[cfg(not(unix))]
            Self::InvalidPathEncoding(root, error) => write!(
                formatter,
                "the worktree registry at {} returned an invalid worktree path: {error}",
                root.display()
            ),
        }
    }
}

impl Error for WorktreeRegistryError {}

impl From<GitError> for WorktreeRegistryError {
    fn from(error: GitError) -> Self { Self::Git(error) }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::env;
    use std::fs;
    use std::path::Path;
    use std::path::PathBuf;
    use std::time::Duration;
    use std::time::UNIX_EPOCH;

    use serde_json::json;
    use tempfile::tempdir;

    use super::CheckoutHead;
    use super::RegisteredWorktreeLocation;
    use super::WorktreeBranchAttachment;
    use super::WorktreeHead;
    use super::WorktreeLiveness;
    use super::WorktreeLivenessObservation;
    use super::WorktreeRegistry;
    use super::WorktreeRegistryError;
    use super::WorktreeRelocation;
    use super::observation;
    use super::registered_worktree_location;
    use crate::fixtures;
    use crate::fixtures::berth_command;
    use crate::git;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::RepositorySnapshot;
    use crate::ids::GitObjectId;
    use crate::ids::WorktreeKind;
    use crate::ledger::CheckoutRepairs;
    use crate::ledger::JournalEvent;
    use crate::ledger::WORKTREE_ID_FILE_NAME;
    use crate::ledger::WorktreeContext;
    use crate::ledger::checkout_names::COORDINATION_RUN_MARKER_FILE_NAME;
    use crate::reservation::RetainedReservationSet;

    #[test]
    fn exchanged_registrations_keep_both_git_markers() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let common = root.path().canonicalize()?;
        let register = |name: &str| -> Result<_, Box<dyn std::error::Error>> {
            let directory = common.join("worktrees").join(name);
            let lane = common.join(name);
            fs::create_dir_all(&directory)?;
            fs::create_dir(&lane)?;
            fs::write(directory.join("commondir"), "../..")?;
            fs::write(
                lane.join(".git"),
                format!("gitdir: {}", directory.display()),
            )?;
            let context = WorktreeContext::discover(&lane)?;
            let id = crate::ids::WorktreeId::new();
            let run = crate::ids::CoordinationRunId::new();
            fs::write(directory.join(WORKTREE_ID_FILE_NAME), id.to_string())?;
            context.publish_coordination_run_marker(id, run)?;
            context.move_marker_to_git(id)?;
            let identity = super::RegisteredWorktreeIdentity::observe(&context);
            assert!(
                matches!(identity, super::RegisteredWorktreeIdentity::Resolved(found, _) if found == id)
            );
            Ok((
                super::WorktreeMarkerSweepContext {
                    context,
                    identity,
                    attachment: WorktreeBranchAttachment::Unreported,
                    head: WorktreeHead::Unavailable,
                },
                directory,
                id,
                run,
            ))
        };
        let (first, a, x, first_run) = register("first")?;
        let (second, b, y, second_run) = register("second")?;
        let temporary = common.join("temporary");
        fs::rename(&a, &temporary)?;
        fs::rename(&b, &a)?;
        fs::rename(temporary, &b)?;
        for (name, directory) in [("first", &b), ("second", &a)] {
            fs::write(
                common.join(name).join(".git"),
                format!("gitdir: {}", directory.display()),
            )?;
        }
        for checkout in [first, second] {
            let mut repairs = CheckoutRepairs::default();
            checkout.sweep_coordination_run_marker(&mut repairs, |id, run| {
                (id, run) == (x, first_run) || (id, run) == (y, second_run)
            });
            assert_eq!(repairs.failures, [] as [(PathBuf, String); 0]);
        }
        for (directory, run) in [(a, second_run), (b, first_run)] {
            assert_eq!(
                fs::read_to_string(directory.join(COORDINATION_RUN_MARKER_FILE_NAME))?.trim(),
                run.to_string()
            );
        }
        Ok(())
    }

    // macOS moves the birth time back to an earlier modification time. Use 2100.
    const REGISTRATION_TIME: Duration = Duration::from_hours(1_139_568);

    const HOLDER_HEAD: &str = "2222222222222222222222222222222222222222";
    const HOLDER_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d";
    const OTHER_HEAD: &str = "3333333333333333333333333333333333333333";
    const OTHER_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e";
    /// The repository that a traced child of a test reads.
    const TRACED_REPOSITORY: &str = "CARGO_BERTH_TEST_TRACED_REPOSITORY";

    const HOLDER_AT_RECORDED_ROOT: LinkedCheckout<'static> = LinkedCheckout {
        folder:       "recorded",
        registration: "holder",
        identity:     HOLDER_ID,
        head:         HOLDER_HEAD,
        state:        "",
    };
    const MOVED_HOLDER: LinkedCheckout<'static> = LinkedCheckout {
        folder:       "moved",
        registration: "holder",
        identity:     HOLDER_ID,
        head:         HOLDER_HEAD,
        state:        "",
    };
    const REPLACEMENT: LinkedCheckout<'static> = LinkedCheckout {
        folder:       "recorded",
        registration: "replacement",
        identity:     OTHER_ID,
        head:         OTHER_HEAD,
        state:        "",
    };
    const IDENTITY_COPY: LinkedCheckout<'static> = LinkedCheckout {
        folder:       "copy",
        registration: "copy",
        identity:     HOLDER_ID,
        head:         OTHER_HEAD,
        state:        "",
    };

    /// A linked checkout, with its folder and its Git directory in one test parent.
    struct LinkedCheckout<'head> {
        folder:       &'static str,
        registration: &'static str,
        identity:     &'static str,
        /// The text of the `HEAD` file.
        head:         &'head str,
        /// The porcelain fields of `git worktree list` after the HEAD.
        state:        &'static str,
    }

    #[test]
    fn a_moved_holder_is_live_when_another_checkout_uses_its_recorded_root() {
        let parent = tempdir().expect("create the checkout parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the checkout parent");
        assert_eq!(
            classify_holder(&root, &[REPLACEMENT, MOVED_HOLDER]),
            moved_holder(&root, WorktreeLiveness::Live)
        );
    }

    #[test]
    fn a_locked_moved_holder_is_unavailable_when_another_checkout_uses_its_recorded_root() {
        let parent = tempdir().expect("create the checkout parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the checkout parent");
        let locked = LinkedCheckout {
            state: "locked\0",
            ..MOVED_HOLDER
        };
        assert_eq!(
            classify_holder(&root, &[REPLACEMENT, locked]),
            moved_holder(&root, WorktreeLiveness::Unavailable)
        );
    }

    /// The checkout at the recorded root can be the holder, so a copy does not replace it.
    #[test]
    fn a_checkout_without_a_valid_identity_at_the_recorded_root_starts_no_search() {
        let parent = tempdir().expect("create the checkout parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the checkout parent");
        let unidentified = LinkedCheckout {
            identity: "invalid",
            ..REPLACEMENT
        };
        assert_eq!(
            classify_holder(&root, &[unidentified, MOVED_HOLDER]),
            observation(WorktreeLiveness::Unknown, WorktreeHead::Unavailable)
        );
    }

    /// A lock on the replacement does not make the replacement the holder.
    #[test]
    fn a_replaced_holder_is_unknown_when_no_checkout_has_its_identity() {
        let parent = tempdir().expect("create the checkout parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the checkout parent");
        let locked = LinkedCheckout {
            state: "locked\0",
            ..REPLACEMENT
        };
        for replacement in [REPLACEMENT, locked] {
            assert_eq!(
                classify_holder(&root, &[replacement]),
                observation(WorktreeLiveness::Unknown, WorktreeHead::Unavailable)
            );
        }
    }

    /// Nothing shows that this checkout is not the holder, so its lock counts.
    #[test]
    fn a_locked_checkout_without_a_valid_identity_at_the_recorded_root_is_unavailable() {
        let parent = tempdir().expect("create the checkout parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the checkout parent");
        let locked = LinkedCheckout {
            identity: "invalid",
            state: "locked\0",
            ..REPLACEMENT
        };
        assert_eq!(
            classify_holder(&root, &[locked]),
            observation(WorktreeLiveness::Unavailable, WorktreeHead::Unavailable)
        );
    }

    #[test]
    fn a_replaced_holder_is_unknown_when_two_checkouts_have_its_identity() {
        let parent = tempdir().expect("create the checkout parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the checkout parent");
        assert_eq!(
            classify_holder(&root, &[REPLACEMENT, MOVED_HOLDER, IDENTITY_COPY]),
            observation(WorktreeLiveness::Unknown, WorktreeHead::Unavailable)
        );
    }

    #[test]
    fn a_holder_at_its_recorded_root_stays_live_beside_an_identity_copy() {
        let parent = tempdir().expect("create the checkout parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the checkout parent");
        assert_eq!(
            classify_holder(&root, &[IDENTITY_COPY, HOLDER_AT_RECORDED_ROOT]),
            observation(
                WorktreeLiveness::Live,
                WorktreeHead::Resolved(HOLDER_HEAD.parse().expect("parse the HEAD"))
            )
        );
    }

    /// A removal can leave the Git directory of the old checkout while a new checkout uses its
    /// root.
    #[test]
    fn a_holder_gets_the_head_of_its_checkout_beside_an_old_registration_of_its_root() {
        let parent = tempdir().expect("create the checkout parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the checkout parent");
        let commit = initialize_with_commit(&root);
        let holder = LinkedCheckout {
            head: &commit.to_string(),
            ..HOLDER_AT_RECORDED_ROOT
        };
        assert_eq!(
            classify_holder(&root, &[REPLACEMENT, holder]),
            observation(WorktreeLiveness::Live, WorktreeHead::Resolved(commit))
        );
    }

    /// The second read finds a folder without a checkout inside the main worktree.
    #[test]
    fn two_registrations_of_one_root_give_only_the_head_of_its_checkout() {
        let parent = tempdir().expect("create the repository parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the repository");
        let commit = register_shared_root(&root);
        let snapshot = RepositorySnapshot::discover(&root).expect("open the repository");

        let heads = WorktreeRegistry::read_heads(&snapshot).expect("read each HEAD");

        let shared_root = root.join(HOLDER_AT_RECORDED_ROOT.folder);
        assert_eq!(
            heads.get(&shared_root),
            Some(&WorktreeHead::Resolved(commit))
        );
        assert_eq!(
            heads.get(&root.join(IDENTITY_COPY.folder)),
            Some(&WorktreeHead::Resolved(
                OTHER_HEAD.parse().expect("parse the HEAD")
            ))
        );
        assert!(matches!(heads.get(&root), Some(WorktreeHead::Resolved(_))));

        let common = root.join(".git");
        let head = common
            .join("worktrees")
            .join(HOLDER_AT_RECORDED_ROOT.registration)
            .join("HEAD");
        let saved = fs::read(&head).expect("read the checkout HEAD");
        fs::write(&head, []).expect("empty the HEAD of the shared checkout");
        let checkout = CheckoutHead::read(&shared_root, &common);
        assert_eq!(checkout.head, WorktreeHead::Unavailable);
        assert!(matches!(
            checkout.attachment,
            WorktreeBranchAttachment::UnreadableHead
        ));
        let unread = snapshot.fresh_observation();
        let list = unread
            .worktree_list_porcelain()
            .expect("list the empty HEAD");
        fs::write(head, saved).expect("restore the checkout HEAD");

        fs::remove_file(shared_root.join(".git")).expect("remove the link to the Git directory");
        let registry = WorktreeRegistry::from_porcelain(&root, &common, list)
            .expect("read the shared root without its Git link");
        assert!(registry.registrations.iter().any(|registration| {
            registration.root == shared_root
                && matches!(
                    registration.attachment,
                    WorktreeBranchAttachment::UnreadableHead
                )
                && registration.head == WorktreeHead::Unavailable
        }));
        let snapshot = RepositorySnapshot::discover(&root).expect("open the repository");
        let heads = WorktreeRegistry::read_heads(&snapshot).expect("read each HEAD");
        assert_eq!(heads.get(&shared_root), Some(&WorktreeHead::Unavailable));
    }

    /// A Git trace covers one process, so this test starts itself again with the trace.
    #[test]
    fn the_head_of_a_shared_root_needs_no_git_process() {
        const TEST: &str =
            "worktree::liveness::tests::the_head_of_a_shared_root_needs_no_git_process";
        if let Some(root) = env::var_os(TRACED_REPOSITORY) {
            let root = PathBuf::from(root);
            let assert_head_of_shared_root = || {
                let snapshot = RepositorySnapshot::discover(&root).expect("open the repository");
                let heads = WorktreeRegistry::read_heads(&snapshot).expect("read each HEAD");
                let head = heads.get(&root.join(HOLDER_AT_RECORDED_ROOT.folder));
                assert!(matches!(head, Some(WorktreeHead::Resolved(_))));
                assert_eq!(head, heads.get(&root));
            };
            // The fixture records a commit in `HEAD`. Then `HEAD` names a branch.
            assert_head_of_shared_root();
            let holder = LinkedCheckout {
                head: "ref: refs/heads/phase",
                ..HOLDER_AT_RECORDED_ROOT
            };
            register(&root, &root.join(".git"), &holder);
            assert_head_of_shared_root();
            return;
        }
        let parent = tempdir().expect("create the repository parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the repository");
        register_shared_root(&root);
        run_git(&root, &["branch", "phase"]);
        let trace = root.join("trace");
        let output = fixtures::capture_git_trace(
            berth_command(env::current_exe().expect("find the test program"))
                .args(["--exact", TEST, "--nocapture"])
                .env(TRACED_REPOSITORY, &root),
            &trace,
        )
        .expect("trace the HEAD reads");
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("running 1 test"),
            "{output:?}"
        );
        assert_eq!(fs::read_to_string(&trace).expect("read the trace"), "");
    }

    /// The old registration records the branch `old`. The checkout at its root uses `phase`.
    #[test]
    fn the_branch_of_an_old_registration_finds_no_checkout() {
        let parent = tempdir().expect("create the repository parent");
        let root = fs::canonicalize(parent.path()).expect("resolve the repository");
        initialize_with_commit(&root);
        for branch in ["old", "phase"] {
            run_git(&root, &["branch", branch]);
        }
        for checkout in [
            LinkedCheckout {
                head: "ref: refs/heads/old",
                ..REPLACEMENT
            },
            LinkedCheckout {
                head: "ref: refs/heads/phase",
                ..HOLDER_AT_RECORDED_ROOT
            },
        ] {
            register(&root, &root.join(".git"), &checkout);
        }
        let snapshot = RepositorySnapshot::discover(&root).expect("open the repository");
        let registry = WorktreeRegistry::read(&snapshot).expect("read the registrations");

        let old = "refs/heads/old".parse().expect("parse the old branch");
        let phase = "refs/heads/phase".parse().expect("parse the branch");
        assert!(registry.context_for_branch(&old).is_none());
        assert_eq!(
            registry
                .context_for_branch(&phase)
                .map(WorktreeContext::repository_root),
            Some(root.join(HOLDER_AT_RECORDED_ROOT.folder).as_path())
        );
    }

    #[test]
    fn duplicate_registrations_name_both_git_directories() {
        let common = tempdir().expect("create the common Git directory");
        let root = common.path().join("checkout");
        let entries = common.path().join("worktrees");
        let first = entries.join("first");
        let second = entries.join("second");
        for directory in [&first, &second] {
            fs::create_dir_all(directory).expect("create the registration");
            fs::write(
                directory.join("gitdir"),
                root.join(".git").as_os_str().as_encoded_bytes(),
            )
            .expect("record the same checkout");
        }
        let mut blockers = Vec::new();
        let directories = super::git::registration_directory(common.path(), &mut blockers);
        assert!(blockers.is_empty(), "{blockers:?}");
        assert_eq!(
            directories.lookup(common.path(), &root),
            Err(format!(
                "multiple Git directories: {}, {}",
                first.display(),
                second.display()
            ))
        );
    }

    #[test]
    fn registry_failures_name_the_repository() {
        let root = Path::new("/recorded/repository");
        let bytes = u8::MAX.to_ne_bytes();
        let cause = std::str::from_utf8(&bytes).expect_err("invalid HEAD");
        for (field, expected) in [
            (bytes.as_slice(), format!("the worktree registry at /recorded/repository returned a non-UTF-8 HEAD: {cause}")),
            (b"bad".as_slice(), "the worktree registry at /recorded/repository returned an invalid HEAD: invalid lowercase full git object identifier: bad".to_owned())
        ] {
            let record = [b"worktree /repo\0HEAD ".as_slice(), field].concat();
            assert_eq!(
                WorktreeRegistry::parse(root, &record).err().map(|error| error.to_string()),
                Some(expected)
            );
        }
        #[cfg(not(unix))]
        {
            let cause = String::from_utf8(bytes.to_vec()).expect_err("invalid path");
            assert_eq!(
                WorktreeRegistry::parse(root, b"worktree \xff")
                    .err()
                    .map(|error| error.to_string()),
                Some(format!(
                    "the worktree registry at /recorded/repository returned an invalid worktree path: {cause}"
                ))
            );
        }
        let result = WorktreeRegistry::parse(root, b"HEAD unknown\0");
        assert_eq!(
            result.as_ref().err().map(ToString::to_string).as_deref(),
            Some("the worktree registry lacks a worktree root in /recorded/repository"),
        );
        assert_eq!(
            WorktreeRegistryError::ObservationWorkerPanicked(root.to_path_buf()).to_string(),
            "the worktree registry observer stopped unexpectedly in /recorded/repository",
        );
    }

    #[test]
    fn the_registry_distinguishes_an_empty_linked_head_from_an_unborn_branch() {
        let directory = tempdir().expect("create the repository directory");
        let root = directory.path().canonicalize().expect("resolve the root");
        run_git(&root, &["init", "--quiet", "--initial-branch=main"]);
        run_git(
            &root,
            &[
                "-c",
                "user.name=Berth",
                "-c",
                "user.email=berth@example.invalid",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "seed",
            ],
        );
        run_git(&root, &["worktree", "add", "--detach", "peer"]);
        run_git(&root, &["checkout", "--orphan", "unborn"]);
        fs::write(root.join(".git/worktrees/peer/HEAD"), []).expect("empty the linked HEAD");
        let list = fixtures::fixture_git_command()
            .args(["worktree", "list", "--porcelain", "-z"])
            .current_dir(&root)
            .bounded_output()
            .expect("list the worktrees");
        assert!(list.status.success(), "{list:?}");

        let registry = WorktreeRegistry::parse(&root, &list.stdout).expect("parse the Git list");
        let [main, peer]: &[_; 2] = registry
            .registrations
            .as_slice()
            .try_into()
            .expect("Git must retain both registrations");
        assert_eq!(main.root, root);
        assert!(matches!(
            main.attachment,
            WorktreeBranchAttachment::Attached(_)
        ));
        assert!(matches!(main.head, WorktreeHead::Resolved(_)), "{list:?}");
        assert_eq!(peer.root, root.join("peer"));
        assert!(
            matches!(peer.attachment, WorktreeBranchAttachment::UnreadableHead),
            "{list:?}"
        );
        assert_eq!(peer.head, WorktreeHead::Unavailable, "{list:?}");
    }

    #[test]
    fn registered_separate_git_directory_main_worktree_is_readable_as_main() {
        let temporary_directory = tempdir().expect("temporary repository parent should exist");
        let repository_root = temporary_directory.path().join("worktree");
        let administrative_directory = temporary_directory.path().join("administrative.git");
        run_git(
            temporary_directory.path(),
            &[
                "init",
                "--quiet",
                "--initial-branch=main",
                "--separate-git-dir",
                administrative_directory
                    .to_str()
                    .expect("administrative path should be UTF-8"),
                repository_root
                    .to_str()
                    .expect("worktree path should be UTF-8"),
            ],
        );
        run_git(&repository_root, &["config", "user.name", "Berth Test"]);
        run_git(
            &repository_root,
            &["config", "user.email", "berth@example.invalid"],
        );
        fs::write(
            repository_root.join("README.md"),
            "separate git directory\n",
        )
        .expect("fixture file should write");
        run_git(&repository_root, &["add", "README.md"]);
        run_git(&repository_root, &["commit", "--quiet", "-m", "initial"]);
        let worktree_context =
            WorktreeContext::discover(&repository_root).expect("main worktree should be readable");

        let location =
            registered_worktree_location(&repository_root, worktree_context.common_git_directory())
                .expect("registered main worktree should be readable");

        assert!(matches!(
            location,
            RegisteredWorktreeLocation::Discovered { context, .. }
                if context.worktree_kind() == WorktreeKind::Main
                    && context.repository_root()
                        == fs::canonicalize(repository_root)
                            .expect("repository root should canonicalize")
        ));
    }

    /// The result for the holder in its new folder.
    fn moved_holder(root: &Path, liveness: WorktreeLiveness) -> WorktreeLivenessObservation {
        WorktreeLivenessObservation {
            liveness,
            relocation: WorktreeRelocation::Relocated {
                current_root: root
                    .join(MOVED_HOLDER.folder)
                    .to_str()
                    .expect("read the moved root")
                    .parse()
                    .expect("parse the moved root"),
            },
            head: WorktreeHead::Resolved(HOLDER_HEAD.parse().expect("parse the HEAD")),
        }
    }

    /// Write a repository with one commit. Return the commit.
    fn initialize_with_commit(root: &Path) -> GitObjectId {
        run_git(root, &["init", "--quiet"]);
        run_git(
            root,
            &[
                "-c",
                "user.name=Berth Test",
                "-c",
                "user.email=berth@example.invalid",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "initial",
            ],
        );
        git::head_object_id(root).expect("read the commit")
    }

    /// Write a repository with an old registration and a checkout at one root, and an identity
    /// copy at another root. Return the HEAD of the checkout.
    fn register_shared_root(root: &Path) -> GitObjectId {
        let commit = initialize_with_commit(root);
        let holder = LinkedCheckout {
            head: &commit.to_string(),
            ..HOLDER_AT_RECORDED_ROOT
        };
        for checkout in [REPLACEMENT, holder, IDENTITY_COPY] {
            register(root, &root.join(".git"), &checkout);
        }
        commit
    }

    /// Write the folder and the Git directory of a linked checkout. Return the folder.
    fn register(root: &Path, common: &Path, checkout: &LinkedCheckout<'_>) -> PathBuf {
        let folder = root.join(checkout.folder);
        let administrative = common.join("worktrees").join(checkout.registration);
        fs::create_dir_all(&folder).expect("create the checkout");
        fs::create_dir_all(&administrative).expect("create the Git directory");
        for (path, text) in [
            (
                folder.join(".git"),
                format!("gitdir: {}\n", administrative.display()),
            ),
            (
                administrative.join("gitdir"),
                format!("{}\n", folder.join(".git").display()),
            ),
            (administrative.join("commondir"), "../..\n".to_owned()),
            (administrative.join("HEAD"), format!("{}\n", checkout.head)),
            (
                administrative.join(WORKTREE_ID_FILE_NAME),
                format!("{}\n", checkout.identity),
            ),
        ] {
            fs::write(path, text).expect("write the registration");
        }
        // Give these synthetic registrations distinct marks even on one clock tick.
        fs::File::open(administrative.join("commondir"))
            .expect("open the registration")
            .set_modified(UNIX_EPOCH + REGISTRATION_TIME)
            .expect("use the inode in the mark");
        folder
    }

    /// Classify a reservation that `HOLDER_ID` claimed at `HOLDER_AT_RECORDED_ROOT`.
    fn classify_holder(
        root: &Path,
        checkouts: &[LinkedCheckout<'_>],
    ) -> WorktreeLivenessObservation {
        let common = root.join(".git");
        let mut porcelain = Vec::new();
        for checkout in checkouts {
            let folder = register(root, &common, checkout);
            porcelain.extend_from_slice(
                format!(
                    "worktree {}\0HEAD {}\0{}\0",
                    folder.display(),
                    checkout.head,
                    checkout.state
                )
                .as_bytes(),
            );
        }
        let mut registry = WorktreeRegistry::from_porcelain(root, &common, &porcelain)
            .expect("parse the registrations");
        for registration in &mut registry.registrations {
            registration.location = registered_worktree_location(&registration.root, &common)
                .expect("read the registration");
        }
        let claim: JournalEvent = serde_json::from_value(json!({
            "schema_version": 2,
            "event_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b",
            "actor": {
                "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c",
                "worktree": HOLDER_ID,
                "run": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f",
            },
            "at": "2026-12-23T00:00:00.000Z",
            "projection_generation": 1,
            "op": "claim",
            "reservation_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a20",
            "scopes": [{"path": "src", "kind": "tree"}],
            "source": {"kind": "explicit"},
            "purpose": {"kind": "not_provided_by_caller"},
            "trunk_at_claim": HOLDER_HEAD,
            "head_snapshot": {
                "kind": "branch",
                "full_ref": "refs/heads/phase",
                "head": HOLDER_HEAD,
            },
            "phase_start_head": HOLDER_HEAD,
            "worktree_root": root.join(HOLDER_AT_RECORDED_ROOT.folder),
            "worktree_administrative_locator":
                format!("worktrees/{}", HOLDER_AT_RECORDED_ROOT.registration),
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": "presented",
        }))
        .expect("read the claim");
        let reservations = RetainedReservationSet::replay(&[claim]).expect("replay the claim");
        let reservation = reservations.iter().next().expect("find the reservation");
        registry.classify(reservation.actor().repository, &common, reservation)
    }

    fn run_git(repository_root: &Path, arguments: &[&str]) {
        let output = fixtures::fixture_git_command()
            .args(arguments)
            .current_dir(repository_root)
            .bounded_output()
            .expect("git should run");
        assert!(
            output.status.success(),
            "git failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
