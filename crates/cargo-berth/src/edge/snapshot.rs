//! One repository observation and the reachability facts edge readiness consumes.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::Path;
use std::path::PathBuf;

use crate::git::FailedGitRead;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::IntegrationTarget;
use crate::reservation::HolderIntegration;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::ReleaseDisposition;
use crate::worktree::WorktreeHead;
use crate::worktree::WorktreeLiveness;

/// Commit availability at the branch where a reservation is judged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum JudgedTargetTip {
    /// The judging branch resolved to this commit.
    Resolved(GitObjectId),
    /// Git could not resolve the judging branch.
    ObjectUnknown,
}

impl JudgedTargetTip {
    /// Read the repository trunk's tip from its branch observation.
    pub(crate) fn repository_trunk(
        targets: &BTreeMap<IntegrationTarget, TargetObservation>,
        trunk: &IntegrationTarget,
    ) -> Self {
        match targets.get(trunk) {
            Some(TargetObservation::Resolved(commit)) => Self::Resolved(commit.clone()),
            Some(
                TargetObservation::Missing
                | TargetObservation::ExtentOnly(_)
                | TargetObservation::ObjectUnknown
                | TargetObservation::NotRead(_),
            )
            | None => Self::ObjectUnknown,
        }
    }
}

/// The branch identity that judges a reservation's integration evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EdgeJudgingTarget {
    /// A resolved recorded branch, or the trunk replacing a missing branch.
    Branch(IntegrationTarget),
    /// Git could not read this recorded branch.
    Unreadable(IntegrationTarget),
}

/// The branch an ordering edge requires, with its relationship to the repository trunk.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum EdgeOrderingTarget {
    RepositoryTrunk(IntegrationTarget),
    SharedTarget(IntegrationTarget),
    CrossTarget {
        predecessor: IntegrationTarget,
        trunk:       IntegrationTarget,
    },
    /// Git could not read this branch, which orders the edge.
    Unreadable(IntegrationTarget),
    /// The value after deserialization, because the wire does not carry this field.
    #[default]
    Unavailable,
}

impl EdgeOrderingTarget {
    pub(crate) fn branch_name(&self) -> &str {
        match self {
            Self::RepositoryTrunk(target)
            | Self::SharedTarget(target)
            | Self::Unreadable(target) => target.short_name(),
            Self::CrossTarget { trunk, .. } => trunk.short_name(),
            Self::Unavailable => "ordering target",
        }
    }

    pub(crate) fn wait_name(&self) -> &str {
        match self {
            Self::RepositoryTrunk(_) | Self::CrossTarget { .. } => "trunk",
            Self::SharedTarget(integration_target) | Self::Unreadable(integration_target) => {
                integration_target.short_name()
            },
            Self::Unavailable => "ordering target",
        }
    }

    /// The step that ends a hold after the trunk got the target of the predecessor as new commits.
    ///
    /// The merge of the target of the successor lets that target fast-forward to the `HEAD`.
    pub(crate) fn new_commits_step(&self, predecessor: &str, successor: &str) -> Option<String> {
        let Self::CrossTarget {
            predecessor: target,
            trunk,
        } = self
        else {
            return None;
        };
        let target = target.short_name();
        let trunk = trunk.short_name();
        Some(format!(
            "If {trunk} gets {target} only as new commits, such as a squash or a rebase, this hold can stay. After {predecessor} lands on {target}, merge {target} and the target of {successor} into the worktree of {successor}. Then land its `HEAD`. This also lands the newer commits of {target}"
        ))
    }
}

/// Whether a protected predecessor or its integration proof has reached the target tip.
///
/// The target tip is the repository trunk, or the proposed tip in `ProposedLanding`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CrossTargetPredecessorReachability {
    /// The predecessor's work is reachable from this target tip.
    Reached(GitObjectId),
    /// No commit that holds the predecessor's work is reachable from the target tip.
    NotReached,
    /// A required commit or the target tip could not be classified.
    ObjectUnknown,
}

/// Evidence for graph predecessors at one target tip, keyed by reservation identity.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CrossTargetPredecessorEvidence(
    HashMap<ReservationId, CrossTargetPredecessorReachability>,
);

impl CrossTargetPredecessorEvidence {
    pub(crate) const fn new(
        evidence: HashMap<ReservationId, CrossTargetPredecessorReachability>,
    ) -> Self {
        Self(evidence)
    }

    fn for_predecessor(
        &self,
        reservation_id: ReservationId,
    ) -> Result<&CrossTargetPredecessorReachability, MissingReadinessFact> {
        self.0
            .get(&reservation_id)
            .ok_or(MissingReadinessFact::CrossTargetPredecessor(reservation_id))
    }
}

/// The direct observation of one recorded integration branch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TargetObservation {
    /// The branch resolves to a commit.
    Resolved(GitObjectId),
    /// The branch ref is absent; its reservations are judged at the repository trunk.
    Missing,
    /// The recorded commit from `MergeExtentKey::trunk` or the local target tip can add protection.
    /// Neither can prove an empty extent or integration.
    ExtentOnly(GitObjectId),
    /// Git could not classify the branch.
    ObjectUnknown,
    /// Git failed before it could read the branch.
    NotRead(FailedGitRead),
}

impl TargetObservation {
    /// The commit shown on the board for this branch.
    pub(crate) fn commit(&self) -> String {
        match self {
            Self::Resolved(commit) => commit.to_string(),
            Self::Missing | Self::ExtentOnly(_) | Self::ObjectUnknown | Self::NotRead(_) => {
                "unresolved".to_owned()
            },
        }
    }
}

/// Lifecycle and git evidence captured for one retained reservation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RepositoryReservationEvidence {
    /// Active work has no protected integration subject.
    Active,
    /// A protected checkpoint has not received a terminal disposition.
    Outstanding {
        /// The commit whose reachability controls the edge.
        protected_tip:      ProtectedReservationTip,
        /// What the one current trunk observation proves.
        integration_status: IntegrationEvidenceStatus,
    },
    /// A disposition exists and retains a protected checkpoint.
    Released {
        /// The commit whose reachability controls the edge.
        protected_tip:      ProtectedReservationTip,
        /// The recorded user or git-backed disposition.
        disposition:        ReleaseDisposition,
        /// What the one current trunk observation proves now.
        integration_status: IntegrationEvidenceStatus,
    },
    /// The journal records integration without a checkpoint.
    IntegrationVerifiedWithoutCheckpoint {
        /// The work head and the integration commit that contains it.
        integration:        HolderIntegration,
        /// Whether the current trunk contains the integration commit.
        integration_status: IntegrationEvidenceStatus,
    },
    /// A user-confirmed retirement occurred before any checkpoint.
    ReleasedWithoutCheckpoint {
        /// The confirmed terminal decision.
        disposition: ReleaseDisposition,
    },
}

/// Repository facts for one retained reservation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RepositoryReservationSnapshot {
    /// The reservation these point-in-time facts describe.
    pub(crate) reservation_id:    ReservationId,
    /// The holder observation kept separate from edge readiness.
    pub(crate) worktree_liveness: WorktreeLiveness,
    /// The holder commit reported by the one worktree-list snapshot.
    pub(crate) worktree_head:     WorktreeHead,
    /// Current lifecycle-specific integration evidence.
    pub(crate) evidence:          RepositoryReservationEvidence,
}

/// What proves whether one successor head has incorporated its predecessor's protected work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SuccessorIncorporationEvidence {
    /// The successor head contains the predecessor's protected tip as an ancestor.
    ProtectedTipAncestor,
    /// The successor head contains the trunk commit the predecessor's integration proof names.
    ///
    /// The predecessor's work reached trunk there, so a successor holding that commit holds the
    /// work -- whatever became of the protected tip, which an amending push rewrites away on every
    /// push while the commit it landed as stays in trunk forever.
    IntegratedTrunkAncestor,
    /// The successor head contains equivalent rewritten protected content.
    ScopedPatchEquivalent,
    /// Neither ancestry nor scoped content proves incorporation.
    NotIncorporated,
    /// The predecessor's protected tip does not resolve, so no head can be compared with it.
    PredecessorUnknown,
    /// The head of the successor's worktree does not resolve.
    SuccessorUnknown,
    /// Git lists no worktree that holds the successor, so there is no head.
    SuccessorWorktreeMissing,
    /// Git lists a worktree at the successor's recorded root, but nothing proves that it is the
    /// holder, so there is no head.
    SuccessorWorktreeUnverified,
    /// Git could not complete the comparison with the successor head.
    ComparisonFailed,
}

/// Successor-incorporation results for one protected graph predecessor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PredecessorSuccessorIncorporation {
    /// Every resolvable successor head received its independent result.
    Classified(HashMap<GitObjectId, SuccessorIncorporationEvidence>),
    /// The predecessor's protected tip does not resolve as a commit.
    PredecessorObjectUnknown,
    /// Git could not complete the grouped ancestry query.
    QueryFailed,
}

/// What a `ProposedLanding` does to one cross-target edge.
pub(super) enum ProposedOrder {
    /// The proposed tip contains the predecessor, or nothing shows that it lands the successor
    /// without the predecessor.
    Kept,
    /// The proposed tip lands the successor without the predecessor.
    PredecessorMissing,
    /// The proposed tip lands the successor, and Git cannot find out if it has the predecessor.
    PredecessorUnknown,
    /// Git cannot find out if the proposed tip has the successor or the predecessor.
    ComparisonFailed,
}

/// Whether a proposed branch tip would land the recorded work of one successor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SuccessorLanding {
    /// The proposed history contains a recorded tip of the successor.
    Proved,
    /// No recorded tip is proved to be in the proposed history, and Git could not judge one of
    /// them.
    Unknown,
}

/// The reservations whose recorded work a proposed branch tip would land.
///
/// A snapshot without a proposed tip has no `successors`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ProposedLanding {
    /// Successors of cross-target edges. A successor that does not land has no entry.
    pub(crate) successors:   HashMap<ReservationId, SuccessorLanding>,
    /// Which predecessors the proposed history contains. `Reached` names the proposed tip.
    pub(crate) predecessors: CrossTargetPredecessorEvidence,
}

impl ProposedLanding {
    fn order(
        &self,
        predecessor: ReservationId,
        successor: ReservationId,
    ) -> Result<ProposedOrder, MissingReadinessFact> {
        let Some(landing) = self.successors.get(&successor) else {
            return Ok(ProposedOrder::Kept);
        };
        Ok(
            match (landing, self.predecessors.for_predecessor(predecessor)?) {
                // Git can remove a replaced tip. With an answer for the predecessor, the query did
                // not fail, so an unknown tip of the successor is no reason to hold.
                (_, CrossTargetPredecessorReachability::Reached(_))
                | (SuccessorLanding::Unknown, CrossTargetPredecessorReachability::NotReached) => {
                    ProposedOrder::Kept
                },
                (SuccessorLanding::Proved, CrossTargetPredecessorReachability::NotReached) => {
                    ProposedOrder::PredecessorMissing
                },
                (SuccessorLanding::Proved, CrossTargetPredecessorReachability::ObjectUnknown) => {
                    ProposedOrder::PredecessorUnknown
                },
                (SuccessorLanding::Unknown, CrossTargetPredecessorReachability::ObjectUnknown) => {
                    ProposedOrder::ComparisonFailed
                },
            },
        )
    }
}

/// One complete repository observation used for every edge-readiness decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RepositorySnapshot {
    /// Each reservation shares its holder’s `MergeExtentKey::trunk` or its Git read failure.
    extent_comparisons:           HashMap<ReservationId, TargetObservation>,
    repository_trunk:             IntegrationTarget,
    targets:                      BTreeMap<IntegrationTarget, TargetObservation>,
    judged_targets:               BTreeMap<IntegrationTarget, JudgedTargetTip>,
    repository_trunk_observation: JudgedTargetTip,
    reservation_targets:          HashMap<ReservationId, IntegrationTarget>,
    reservations:                 HashMap<ReservationId, RepositoryReservationSnapshot>,
    successor_incorporation:      HashMap<ReservationId, PredecessorSuccessorIncorporation>,
    cross_target_predecessors:    CrossTargetPredecessorEvidence,
    proposed_landing:             ProposedLanding,
}

impl RepositorySnapshot {
    /// Assemble one repository observation from its complete typed facts.
    pub(crate) fn new(
        repository_trunk: IntegrationTarget,
        targets: BTreeMap<IntegrationTarget, TargetObservation>,
        reservation_targets: HashMap<ReservationId, IntegrationTarget>,
        reservations: Vec<RepositoryReservationSnapshot>,
        successor_incorporation: Vec<(ReservationId, PredecessorSuccessorIncorporation)>,
        cross_target_predecessors: CrossTargetPredecessorEvidence,
    ) -> Self {
        let trunk_observation = JudgedTargetTip::repository_trunk(&targets, &repository_trunk);
        let judged_targets = targets
            .iter()
            .map(|(target, target_observation)| {
                let judged_target_tip = match target_observation {
                    TargetObservation::Resolved(commit) => {
                        JudgedTargetTip::Resolved(commit.clone())
                    },
                    TargetObservation::Missing if target != &repository_trunk => {
                        trunk_observation.clone()
                    },
                    TargetObservation::Missing
                    | TargetObservation::ExtentOnly(_)
                    | TargetObservation::ObjectUnknown
                    | TargetObservation::NotRead(_) => JudgedTargetTip::ObjectUnknown,
                };
                (target.clone(), judged_target_tip)
            })
            .collect();
        Self {
            extent_comparisons: HashMap::new(),
            repository_trunk,
            targets,
            judged_targets,
            repository_trunk_observation: trunk_observation,
            reservation_targets,
            reservations: reservations
                .into_iter()
                .map(|snapshot| (snapshot.reservation_id, snapshot))
                .collect(),
            successor_incorporation: successor_incorporation.into_iter().collect(),
            cross_target_predecessors,
            proposed_landing: ProposedLanding::default(),
        }
    }

    /// Add what the proposed branch tip would land.
    pub(crate) fn with_proposed_landing(mut self, proposed_landing: ProposedLanding) -> Self {
        self.proposed_landing = proposed_landing;
        self
    }

    /// Read what the proposed branch tip does to the edge between two reservations.
    pub(super) fn proposed_order(
        &self,
        predecessor: ReservationId,
        successor: ReservationId,
    ) -> Result<ProposedOrder, MissingReadinessFact> {
        self.proposed_landing.order(predecessor, successor)
    }

    pub(crate) fn reservation(
        &self,
        reservation_id: ReservationId,
    ) -> Result<&RepositoryReservationSnapshot, MissingReadinessFact> {
        self.reservations
            .get(&reservation_id)
            .ok_or(MissingReadinessFact::Reservation(reservation_id))
    }

    /// Set the comparisons for holders without a readable proof target.
    pub(crate) fn set_extent_comparisons(
        &mut self,
        comparisons: HashMap<ReservationId, TargetObservation>,
    ) {
        self.extent_comparisons = comparisons;
    }

    /// Keep the comparisons when reconciliation replaces the edge snapshot.
    pub(crate) fn inherit_extent_comparisons(&mut self, previous: &mut Self) {
        self.extent_comparisons = std::mem::take(&mut previous.extent_comparisons);
    }

    /// Use the same [`TargetObservation`] in `observe_merge_extent` and in the retry of selected
    /// files by `unread_holder::judge_holder`.
    pub(crate) fn holder_extent_target(&self, id: ReservationId) -> &TargetObservation {
        self.extent_comparisons
            .get(&id)
            .unwrap_or_else(|| self.extent_target(self.recorded_target(id)))
    }

    /// If the target is [`TargetObservation::Missing`] or has no entry, use the observation of
    /// `repository_trunk`.
    pub(crate) fn extent_target(&self, target: &IntegrationTarget) -> &TargetObservation {
        match self.targets.get(target) {
            Some(TargetObservation::Missing) | None => self
                .targets
                .get(&self.repository_trunk)
                .unwrap_or(&TargetObservation::ObjectUnknown),
            Some(observation) => observation,
        }
    }

    /// Borrow the configured repository trunk branch.
    pub(crate) const fn repository_trunk_target(&self) -> &IntegrationTarget {
        &self.repository_trunk
    }

    /// Borrow every recorded branch observation, including the repository trunk.
    pub(crate) const fn targets(&self) -> &BTreeMap<IntegrationTarget, TargetObservation> {
        &self.targets
    }

    /// Borrow a reservation's recorded target branch.
    pub(crate) fn recorded_target(&self, reservation_id: ReservationId) -> &IntegrationTarget {
        self.reservation_targets
            .get(&reservation_id)
            .unwrap_or(&self.repository_trunk)
    }

    /// Whether one readable branch judges both reservations.
    pub(crate) fn shares_judging_target(
        &self,
        predecessor: ReservationId,
        successor: ReservationId,
    ) -> bool {
        matches!(
            (
                self.judging_target(predecessor),
                self.judging_target(successor),
            ),
            (
                EdgeJudgingTarget::Branch(before),
                EdgeJudgingTarget::Branch(after)
            ) if before == after
        )
    }

    /// Borrow the observation at which this reservation is judged.
    pub(crate) fn target_for(&self, reservation_id: ReservationId) -> &JudgedTargetTip {
        let integration_target = self.recorded_target(reservation_id);
        self.judged_targets
            .get(integration_target)
            .unwrap_or_else(|| self.repository_trunk())
    }

    /// Borrow the direct repository trunk observation for trunk-level rules.
    pub(crate) const fn repository_trunk(&self) -> &JudgedTargetTip {
        &self.repository_trunk_observation
    }

    /// Return the branch identity used to judge this reservation, independent of its tip.
    pub(crate) fn judging_target(&self, reservation_id: ReservationId) -> EdgeJudgingTarget {
        let integration_target = self.recorded_target(reservation_id);
        match self.targets.get(integration_target) {
            Some(TargetObservation::Resolved(_)) => {
                EdgeJudgingTarget::Branch(integration_target.clone())
            },
            Some(TargetObservation::Missing) => {
                EdgeJudgingTarget::Branch(self.repository_trunk.clone())
            },
            Some(
                TargetObservation::ExtentOnly(_)
                | TargetObservation::ObjectUnknown
                | TargetObservation::NotRead(_),
            )
            | None => EdgeJudgingTarget::Unreadable(integration_target.clone()),
        }
    }

    pub(super) fn cross_target_predecessor(
        &self,
        reservation_id: ReservationId,
    ) -> Result<&CrossTargetPredecessorReachability, MissingReadinessFact> {
        self.cross_target_predecessors
            .for_predecessor(reservation_id)
    }

    /// Retain actual trunk reachability while a non-trunk target is proposed.
    pub(crate) const fn cross_target_predecessor_evidence(
        &self,
    ) -> &CrossTargetPredecessorEvidence {
        &self.cross_target_predecessors
    }

    /// Carry all target facts into a successor snapshot.
    pub(crate) fn target_facts(
        &self,
    ) -> (
        IntegrationTarget,
        BTreeMap<IntegrationTarget, TargetObservation>,
        HashMap<ReservationId, IntegrationTarget>,
    ) {
        (
            self.repository_trunk.clone(),
            self.targets.clone(),
            self.reservation_targets.clone(),
        )
    }

    pub(super) fn successor_incorporation_evidence(
        &self,
        predecessor: ReservationId,
        successor: ReservationId,
    ) -> Result<SuccessorIncorporationEvidence, MissingReadinessFact> {
        let successor = self.reservation(successor)?;
        let WorktreeHead::Resolved(successor_head) = &successor.worktree_head else {
            return Ok(match successor.worktree_liveness {
                WorktreeLiveness::Orphaned => {
                    SuccessorIncorporationEvidence::SuccessorWorktreeMissing
                },
                WorktreeLiveness::Unknown => {
                    SuccessorIncorporationEvidence::SuccessorWorktreeUnverified
                },
                WorktreeLiveness::Live
                | WorktreeLiveness::OrphanCandidate
                | WorktreeLiveness::Unavailable => SuccessorIncorporationEvidence::SuccessorUnknown,
            });
        };
        let predecessor_successor_incorporation = self
            .successor_incorporation
            .get(&predecessor)
            .ok_or(MissingReadinessFact::PredecessorIncorporation(predecessor))?;
        match predecessor_successor_incorporation {
            PredecessorSuccessorIncorporation::Classified(successor_heads) => successor_heads
                .get(successor_head)
                .copied()
                .ok_or(MissingReadinessFact::SuccessorIncorporation {
                    predecessor,
                    successor: successor.reservation_id,
                }),
            PredecessorSuccessorIncorporation::PredecessorObjectUnknown => {
                Ok(SuccessorIncorporationEvidence::PredecessorUnknown)
            },
            PredecessorSuccessorIncorporation::QueryFailed => {
                Ok(SuccessorIncorporationEvidence::ComparisonFailed)
            },
        }
    }
}

/// A repository snapshot lacks a fact required to classify an edge.
#[derive(Debug)]
pub(crate) enum MissingReadinessFact {
    /// The snapshot contains no entry for this reservation.
    Reservation(ReservationId),
    /// The snapshot lacks trunk reachability for a cross-target predecessor.
    CrossTargetPredecessor(ReservationId),
    /// The snapshot contains no incorporation result for this protected predecessor.
    PredecessorIncorporation(ReservationId),
    /// A classified predecessor omitted one of its direct successor heads.
    SuccessorIncorporation {
        /// The protected predecessor whose classification omitted a head.
        predecessor: ReservationId,
        /// The direct successor whose head received no result.
        successor:   ReservationId,
    },
}

impl Display for MissingReadinessFact {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reservation(reservation_id) => write!(
                formatter,
                "repository snapshot has no reservation {reservation_id}"
            ),
            Self::CrossTargetPredecessor(reservation_id) => write!(
                formatter,
                "repository snapshot has no trunk evidence for predecessor {reservation_id}"
            ),
            Self::PredecessorIncorporation(reservation_id) => write!(
                formatter,
                "repository snapshot has no successor-incorporation evidence for {reservation_id}"
            ),
            Self::SuccessorIncorporation {
                predecessor,
                successor,
            } => write!(
                formatter,
                "repository snapshot has no incorporation evidence from predecessor {predecessor} to successor {successor}"
            ),
        }
    }
}

impl Error for MissingReadinessFact {}

/// A missing readiness fact at the checkout that requested the decision.
#[derive(Debug)]
pub(crate) struct ReadinessError {
    root: PathBuf,
    fact: MissingReadinessFact,
}

impl ReadinessError {
    pub(crate) fn at(root: &Path, fact: MissingReadinessFact) -> Self {
        Self {
            root: root.to_owned(),
            fact,
        }
    }
}

impl Display for ReadinessError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Cannot determine readiness at {}: {}",
            self.root.display(),
            self.fact
        )
    }
}

impl Error for ReadinessError {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::collections::HashMap;
    use std::error::Error;

    use super::CrossTargetPredecessorEvidence;
    use super::EdgeJudgingTarget;
    use super::MissingReadinessFact;
    use super::Path;
    use super::ReadinessError;
    use super::RepositorySnapshot;
    use super::TargetObservation;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ledger::IntegrationTarget;

    #[test]
    fn readiness_errors_name_the_checkout_and_missing_fact() {
        let predecessor = ReservationId::new();
        let successor = ReservationId::new();
        for (fact, expected) in [
            (
                MissingReadinessFact::Reservation(predecessor),
                format!("reservation {predecessor}"),
            ),
            (
                MissingReadinessFact::CrossTargetPredecessor(predecessor),
                format!("trunk evidence for predecessor {predecessor}"),
            ),
            (
                MissingReadinessFact::PredecessorIncorporation(predecessor),
                format!("successor-incorporation evidence for {predecessor}"),
            ),
            (
                MissingReadinessFact::SuccessorIncorporation {
                    predecessor,
                    successor,
                },
                format!(
                    "incorporation evidence from predecessor {predecessor} to successor {successor}"
                ),
            ),
        ] {
            assert_eq!(
                ReadinessError::at(Path::new("/repo"), fact).to_string(),
                format!(
                    "Cannot determine readiness at /repo: repository snapshot has no {expected}"
                )
            );
        }
    }

    #[test]
    fn judging_target_uses_branch_identity_and_missing_target_fallback()
    -> Result<(), Box<dyn Error>> {
        let trunk = IntegrationTarget::from_branch_argument("main")?;
        let first = IntegrationTarget::from_branch_argument("integration-first")?;
        let second = IntegrationTarget::from_branch_argument("integration-second")?;
        let missing = IntegrationTarget::from_branch_argument("deleted")?;
        let unknown = IntegrationTarget::from_branch_argument("unreadable")?;
        let shared_tip: GitObjectId = "0123456789abcdef0123456789abcdef01234567".parse()?;
        let trunk_id = ReservationId::new();
        let first_id = ReservationId::new();
        let second_id = ReservationId::new();
        let missing_id = ReservationId::new();
        let unknown_id = ReservationId::new();
        let snapshot = RepositorySnapshot::new(
            trunk.clone(),
            BTreeMap::from([
                (
                    trunk.clone(),
                    TargetObservation::Resolved(shared_tip.clone()),
                ),
                (
                    first.clone(),
                    TargetObservation::Resolved(shared_tip.clone()),
                ),
                (second.clone(), TargetObservation::Resolved(shared_tip)),
                (missing.clone(), TargetObservation::Missing),
                (unknown.clone(), TargetObservation::ObjectUnknown),
            ]),
            HashMap::from([
                (trunk_id, trunk.clone()),
                (first_id, first.clone()),
                (second_id, second.clone()),
                (missing_id, missing),
                (unknown_id, unknown.clone()),
            ]),
            Vec::new(),
            Vec::new(),
            CrossTargetPredecessorEvidence::default(),
        );
        assert_eq!(
            snapshot.judging_target(trunk_id),
            EdgeJudgingTarget::Branch(trunk.clone())
        );
        assert_eq!(
            snapshot.judging_target(missing_id),
            EdgeJudgingTarget::Branch(trunk)
        );
        assert_eq!(
            snapshot.judging_target(unknown_id),
            EdgeJudgingTarget::Unreadable(unknown)
        );
        assert_eq!(
            snapshot.judging_target(first_id),
            EdgeJudgingTarget::Branch(first)
        );
        assert_eq!(
            snapshot.judging_target(second_id),
            EdgeJudgingTarget::Branch(second)
        );
        assert_ne!(
            snapshot.judging_target(first_id),
            snapshot.judging_target(second_id)
        );
        Ok(())
    }
}
