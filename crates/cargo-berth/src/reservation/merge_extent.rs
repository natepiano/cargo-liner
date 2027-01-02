//! Branch merge protection, kept independently of a run's declared editing scope.

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use crate::drift::WorkingTreeFingerprint;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::scope::ScopeContainmentIndex;

/// Every repository fact whose movement can change the branch's merge surface.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct MergeExtentKey {
    /// Movement of the reservation's target can integrate an otherwise unchanged holder.
    #[schemars(with = "String")]
    pub(crate) trunk:             GitObjectId,
    /// The branch tip whose net change will reach the reservation's target.
    #[schemars(with = "String")]
    pub(crate) head:              GitObjectId,
    /// Uncommitted paths independently extend that net change.
    pub(crate) working_tree:      WorkingTreeFingerprint,
    /// The reservations whose shares together reconstruct this observation.
    #[serde(
        default,
        skip_serializing_if = "HolderMergeExtentCoverage::is_full_holder"
    )]
    pub(crate) reservation_group: HolderMergeExtentCoverage,
    /// The work of this reservation on a claim branch that the holder left. A holder that returns
    /// to the branch has a key without this work, so no pass can use the older answer again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) left_branch:       Option<LeftClaimBranch>,
}

/// The unmerged paths of one reservation on its claim branch while the holder is at another commit.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct LeftClaimBranch {
    /// The tip of the claim branch.
    #[schemars(with = "String")]
    pub(crate) tip:    GitObjectId,
    /// The paths of the reservation that the branch changes and the holder's commit does not have.
    pub(crate) scopes: ReservationScopeSet,
}

/// Whether a cached extent covers the holder or depends on sibling shares.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum HolderMergeExtentCoverage {
    /// A lone reservation, or a legacy observation, holds the complete surface.
    #[default]
    FullHolder,
    /// Every named reservation must still contribute its share before the cache is reusable.
    ReservationShares { reservation_ids: Vec<ReservationId> },
}

impl HolderMergeExtentCoverage {
    const fn is_full_holder(&self) -> bool { matches!(self, Self::FullHolder) }
}

impl MergeExtentKey {
    /// Whether the observation taken under this key found nothing at all left to integrate.
    ///
    /// An empty derivation already means `git::unmerged_branch_paths` returned no path, but that
    /// is a statement about paths. This is the stronger statement the key itself carries: the
    /// branch tip was trunk, and [`WorkingTreeFingerprint`] held no tracked and no untracked path.
    /// A holder proved that and then lost its worktree has no work anywhere for a later
    /// observation to find.
    pub(crate) fn proves_nothing_outstanding(&self) -> bool {
        self.head == self.trunk
            && self.working_tree.tracked_paths.is_empty()
            && self.working_tree.untracked_paths.is_empty()
    }
}

/// A failed read keeps earlier protection. A partial comparison can add files.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum RetainedMergeEvidence {
    /// No complete observation has succeeded.
    NotDerived {
        /// The declaration and any additional files that partial comparisons found.
        protection: ReservationScopeSet,
    },
    /// A completed observation proved that the branch held no unmerged paths.
    Empty {
        /// The exact inputs that proved this empty answer.
        key: MergeExtentKey,
    },
    /// A complete observation supplied a key. Later comparisons can extend protection.
    Protected {
        /// The latest comparison key. It can describe only part of the protection.
        key:    MergeExtentKey,
        /// All paths that still need protection.
        scopes: ReservationScopeSet,
        /// Earlier scopes that the current comparison does not explain.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        kept:   Vec<ReservationScope>,
    },
}

/// The branch's independently observed merge protection, including inability to answer.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum MergeExtent {
    /// Replay of an acquisition predating derivation must still protect its declaration.
    NotDerived {
        /// The immutable acquisition scope protects until the first successful observation.
        protection: ReservationScopeSet,
    },
    /// Successful emptiness ends merge protection, and ends the run once it has done work.
    Empty {
        /// The exact inputs that proved this empty answer.
        key: MergeExtentKey,
    },
    /// Exactly the net branch change and its currently dirty paths are protected.
    Protected {
        /// The exact inputs that established the protected surface.
        key:    MergeExtentKey,
        /// Net branch and dirty paths, independent of the run's declaration.
        scopes: ReservationScopeSet,
    },
    /// An incomplete observation retains protection and can add files.
    Unavailable {
        /// Earlier evidence and any additional protection.
        retained_evidence: RetainedMergeEvidence,
        /// Why the current observation could not establish a replacement answer.
        failure:           String,
    },
}

/// A reservation's merge extent as it bears on protection now, following release.
///
/// Reconciliation stops observing a reservation once it is released, and
/// `Reservation::edit_blocking_status` answers `Clear` for every released lifecycle, so the
/// stored [`MergeExtent`] of a released reservation is only its last observation before release.
/// `Released` publishes that observation under its own `status` so no reader takes it for live
/// protection; `Live` serializes exactly as the [`MergeExtent`] it wraps.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "effective_merge_extent")]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum EffectiveMergeExtent {
    /// Release ended this extent's protection; it refuses nothing.
    Released {
        /// The merge extent last observed before release, kept for audit.
        at_release: MergeExtent,
    },
    /// An active or outstanding reservation's current merge protection.
    #[serde(untagged)]
    Live(MergeExtent),
}

/// Whether the selected refusal ground currently protects any paths.
pub(crate) enum ReservationProtection<'scopes> {
    /// This ground refuses nothing.
    Clear,
    /// This ground protects this complete nonempty scope set.
    Protected(&'scopes ReservationScopeSet),
}

impl MergeExtent {
    /// Use the same failure text when release reads the recorded observation.
    pub(crate) fn holder_unavailable(root: &CanonicalWorktreeRoot) -> String {
        format!("cannot derive merge extent: holder worktree {root} is unavailable")
    }

    /// Name the holder worktree whose HEAD changed while a pass read its files.
    pub(crate) fn holder_moved(root: &CanonicalWorktreeRoot) -> String {
        format!(
            "the HEAD of holder worktree {root} changed while cargo-berth read it; the next command reads it again"
        )
    }

    /// Return the group from the latest retained comparison key.
    pub(crate) const fn holder_coverage(&self) -> &HolderMergeExtentCoverage {
        match self.last_observed_key() {
            Some(key) => &key.reservation_group,
            None => &HolderMergeExtentCoverage::FullHolder,
        }
    }

    /// Return the latest comparison key after the first complete observation.
    pub(crate) const fn last_observed_key(&self) -> Option<&MergeExtentKey> {
        match self {
            Self::Empty { key }
            | Self::Protected { key, .. }
            | Self::Unavailable {
                retained_evidence:
                    RetainedMergeEvidence::Empty { key } | RetainedMergeEvidence::Protected { key, .. },
                ..
            } => Some(key),
            Self::NotDerived { .. }
            | Self::Unavailable {
                retained_evidence: RetainedMergeEvidence::NotDerived { .. },
                ..
            } => None,
        }
    }

    /// The commit that a checkpoint of this work names.
    ///
    /// It is the tip of a claim branch that the holder left when all the committed paths are there.
    /// Otherwise it is the holder's own commit.
    pub(crate) fn work_tip(&self) -> Option<&GitObjectId> {
        let key = self.last_observed_key()?;
        let (Some(left), ReservationProtection::Protected(scopes)) =
            (&key.left_branch, self.protection())
        else {
            return Some(&key.head);
        };
        let all_on_left_branch = scopes.as_slice().iter().all(|scope| {
            left.scopes.as_slice().contains(scope)
                || key.working_tree.tracked_paths.contains(&scope.path)
                || key.working_tree.untracked_paths.contains(&scope.path)
        });
        Some(if all_on_left_branch {
            &left.tip
        } else {
            &key.head
        })
    }

    /// Normalize a successfully derived surface, admitting an ordinary empty answer.
    pub(crate) fn derived(key: MergeExtentKey, scopes: Vec<ReservationScope>) -> Self {
        match ReservationScopeSet::try_from(scopes) {
            Ok(scopes) => Self::Protected { key, scopes },
            Err(_) => Self::Empty { key },
        }
    }

    pub(crate) fn only_target_changed(
        &self,
        current: &MergeExtentKey,
        left_branch: Option<&LeftClaimBranch>,
    ) -> bool {
        let (Self::Empty { key } | Self::Protected { key, .. }) = self else {
            return false;
        };
        key.trunk != current.trunk
            && key.head == current.head
            && key.working_tree == current.working_tree
            && key.reservation_group == current.reservation_group
            && key.left_branch.as_ref() == left_branch
    }

    /// Only an observation of all three unchanged inputs may reuse a successful answer.
    pub(crate) fn matches_key(&self, expected_merge_extent_key: &MergeExtentKey) -> bool {
        match self {
            Self::Empty { key } | Self::Protected { key, .. } => key == expected_merge_extent_key,
            Self::NotDerived { .. } | Self::Unavailable { .. } => false,
        }
    }

    /// Preserve evidence across failure without reading or growing the editing scope.
    pub(crate) fn unavailable(&self, failure: String) -> Self {
        let retained_evidence = match self {
            Self::NotDerived { protection } => RetainedMergeEvidence::NotDerived {
                protection: protection.clone(),
            },
            Self::Empty { key } => RetainedMergeEvidence::Empty { key: key.clone() },
            Self::Protected { key, scopes } => RetainedMergeEvidence::Protected {
                key:    key.clone(),
                scopes: scopes.clone(),
                kept:   Vec::new(),
            },
            Self::Unavailable {
                retained_evidence, ..
            } => retained_evidence.clone(),
        };
        Self::Unavailable {
            retained_evidence,
            failure,
        }
    }

    /// A comparison without a proof target can only add protection.
    pub(crate) fn grow_protection_without_target(&self, share: Self, failure: String) -> Self {
        let (key, files) = match share {
            Self::Empty { key } => (key, Vec::new()),
            Self::Protected { key, scopes } => (key, scopes.as_slice().to_vec()),
            Self::NotDerived { .. } | Self::Unavailable { .. } => return self.unavailable(failure),
        };
        let has_key = self.last_observed_key().is_some();
        let mut kept = Vec::new();
        let scopes = match self.protection() {
            ReservationProtection::Clear => {
                let Ok(scopes) = ReservationScopeSet::try_from(files) else {
                    return self.unavailable(failure);
                };
                scopes
            },
            ReservationProtection::Protected(recorded) => {
                if has_key {
                    let explained = ScopeContainmentIndex::new(files.iter());
                    kept.extend(
                        recorded
                            .as_slice()
                            .iter()
                            .filter(|scope| !explained.contains(scope))
                            .cloned(),
                    );
                }
                let covered = ScopeContainmentIndex::new(recorded.as_slice().iter());
                let added = files
                    .into_iter()
                    .filter(|file| !covered.contains(file))
                    .collect::<Vec<_>>();
                recorded.with_added(&added)
            },
        };
        let retained_evidence = if has_key {
            RetainedMergeEvidence::Protected { key, scopes, kept }
        } else {
            RetainedMergeEvidence::NotDerived { protection: scopes }
        };
        Self::Unavailable {
            retained_evidence,
            failure,
        }
    }

    /// Earlier scopes that the latest comparison cannot explain.
    const fn kept(&self) -> &[ReservationScope] {
        match self {
            Self::Unavailable {
                retained_evidence: RetainedMergeEvidence::Protected { kept, .. },
                ..
            } => kept.as_slice(),
            _ => &[],
        }
    }

    /// Whether any scope still protects work that the latest comparison cannot explain.
    pub(crate) const fn has_kept_scopes(&self) -> bool { !self.kept().is_empty() }

    /// List the paths that prevent a release after the holder leaves.
    pub(crate) fn kept_path_list(&self) -> String {
        self.kept()
            .iter()
            .map(|scope| scope.path.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Explain why the saved commits cannot prove that all work reached the target.
    pub(crate) fn kept_work_detail(paths: &str) -> String {
        format!(
            "An earlier comparison found work in {paths} that the recorded commits do not explain."
        )
    }

    /// Containment can exclude only scopes that the current comparison explains.
    pub(super) fn kept_scopes(&self) -> ScopeContainmentIndex<'_> {
        ScopeContainmentIndex::new(self.kept().iter())
    }

    /// Whether the reservation has observed work after its first complete observation.
    ///
    /// An acquisition's declaration is not observed work, so `NotDerived` answers false.
    pub(crate) const fn observed_unmerged_work(&self) -> bool {
        matches!(
            self,
            Self::Protected { .. }
                | Self::Unavailable {
                    retained_evidence: RetainedMergeEvidence::Protected { .. },
                    ..
                }
        )
    }

    /// Read only this ground's own protection, including retained failure evidence.
    pub(crate) const fn protection(&self) -> ReservationProtection<'_> {
        match self {
            Self::Empty { .. }
            | Self::Unavailable {
                retained_evidence: RetainedMergeEvidence::Empty { .. },
                ..
            } => ReservationProtection::Clear,
            Self::NotDerived { protection }
            | Self::Unavailable {
                retained_evidence: RetainedMergeEvidence::NotDerived { protection },
                ..
            } => ReservationProtection::Protected(protection),
            Self::Protected { scopes, .. }
            | Self::Unavailable {
                retained_evidence: RetainedMergeEvidence::Protected { scopes, .. },
                ..
            } => ReservationProtection::Protected(scopes),
        }
    }

    /// Whether this ground protects a path of the given scopes.
    pub(crate) fn protects_any(&self, scopes: &ReservationScopeSet) -> bool {
        let ReservationProtection::Protected(protected) = self.protection() else {
            return false;
        };
        let scopes = ScopeContainmentIndex::new(scopes.as_slice().iter());
        protected
            .as_slice()
            .iter()
            .any(|path| scopes.contains(path))
    }

    /// The key of a completed observation that proved emptiness, including through a later failure.
    ///
    /// `NotDerived` has no key because no observation has succeeded, and a `Protected` ground
    /// proved the opposite, so both answer `None` and no caller can read a key that did not come
    /// from a proof of emptiness.
    pub(crate) const fn proved_empty_key(&self) -> Option<&MergeExtentKey> {
        match self {
            Self::Empty { key }
            | Self::Unavailable {
                retained_evidence: RetainedMergeEvidence::Empty { key },
                ..
            } => Some(key),
            Self::NotDerived { .. } | Self::Protected { .. } | Self::Unavailable { .. } => None,
        }
    }

    /// Whether "retains its previous merge protection" is true of this ground.
    ///
    /// [`Self::protection`] owns the mapping from evidence to refusal, so this asks it rather than
    /// reading the variants a second time. A failure over `RetainedMergeEvidence::Empty` retains a
    /// completed observation that the branch held no unmerged paths, which is retained emptiness
    /// and not retained protection, so `Alert::MergeExtentUnavailable` must not be raised for it.
    pub(crate) const fn retains_protection(&self) -> bool {
        matches!(self.protection(), ReservationProtection::Protected(_))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Error;
    use serde_json::json;

    use super::EffectiveMergeExtent;
    use super::MergeExtent;
    use super::RetainedMergeEvidence;

    #[test]
    fn old_protected_evidence_round_trips_without_kept_scopes() -> Result<(), Error> {
        let old = json!({
            "status": "protected",
            "key": {
                "head": "1111111111111111111111111111111111111111",
                "trunk": "2222222222222222222222222222222222222222",
                "working_tree": {"tracked_paths": [], "untracked_paths": []}
            },
            "scopes": [{"kind": "file", "path": "a.rs"}]
        });
        let evidence: RetainedMergeEvidence = serde_json::from_value(old.clone())?;
        assert_eq!(serde_json::to_value(evidence)?, old);
        Ok(())
    }

    fn not_derived_merge_extent() -> Result<MergeExtent, Box<dyn std::error::Error>> {
        Ok(serde_json::from_value(json!({
            "status": "not_derived",
            "protection": [{"kind": "file", "path": "src/lib.rs"}],
        }))?)
    }

    #[test]
    fn live_merge_extent_serializes_exactly_as_the_extent_it_wraps()
    -> Result<(), Box<dyn std::error::Error>> {
        let merge_extent = not_derived_merge_extent()?;

        assert_eq!(
            serde_json::to_string(&EffectiveMergeExtent::Live(merge_extent.clone()))?,
            serde_json::to_string(&merge_extent)?
        );
        let effective_merge_extent: EffectiveMergeExtent =
            serde_json::from_value(serde_json::to_value(&merge_extent)?)?;
        assert_eq!(
            effective_merge_extent,
            EffectiveMergeExtent::Live(merge_extent)
        );
        Ok(())
    }

    #[test]
    fn released_merge_extent_nests_the_extent_at_release_under_its_own_status()
    -> Result<(), Box<dyn std::error::Error>> {
        let at_release = not_derived_merge_extent()?;
        let released = EffectiveMergeExtent::Released {
            at_release: at_release.clone(),
        };

        let released_json = serde_json::to_value(&released)?;
        assert_eq!(
            released_json,
            json!({"status": "released", "at_release": serde_json::to_value(&at_release)?})
        );
        assert_eq!(
            serde_json::from_value::<EffectiveMergeExtent>(released_json)?,
            released
        );
        Ok(())
    }
}
