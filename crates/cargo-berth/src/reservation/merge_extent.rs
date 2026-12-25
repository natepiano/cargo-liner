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
use crate::scope::PathCase;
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

/// Evidence retained through failure, distinguishing an initial declaration from a successful
/// observation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum RetainedMergeEvidence {
    /// No Git observation has succeeded; keep the acquisition's conservative protection.
    NotDerived {
        /// The immutable acquisition scope protects until the first successful observation.
        protection: ReservationScopeSet,
    },
    /// A completed observation proved that the branch held no unmerged paths.
    Empty {
        /// The exact inputs that proved this empty answer.
        key: MergeExtentKey,
    },
    /// A completed observation established these exact unmerged paths.
    Protected {
        /// The exact inputs that established the protected surface.
        key:    MergeExtentKey,
        /// Net branch and dirty paths, independent of the run's declaration.
        scopes: ReservationScopeSet,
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
    /// Failure preserves the last answer and explains why no fresh answer is available.
    Unavailable {
        /// The preceding answer, or explicit evidence that none has yet succeeded.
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

    /// Return `MergeExtentKey.reservation_group` from the last successful `MergeExtent`
    /// observation.
    pub(crate) const fn holder_coverage(&self) -> &HolderMergeExtentCoverage {
        match self.last_observed_key() {
            Some(key) => &key.reservation_group,
            None => &HolderMergeExtentCoverage::FullHolder,
        }
    }

    /// Return the key of the last successful observation, or `None` before the first one.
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

    /// Whether a completed observation last found unmerged paths, including through failure.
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

    /// Whether this ground protects each path of the given scope.
    pub(crate) fn protects_all(&self, scope: &ReservationScope, path_case: PathCase) -> bool {
        let ReservationProtection::Protected(protected) = self.protection() else {
            return false;
        };
        protected
            .as_slice()
            .iter()
            .any(|path| path.contains(scope, path_case))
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
    use serde_json::json;

    use super::EffectiveMergeExtent;
    use super::MergeExtent;
    use crate::ledger::ReservationScope;
    use crate::scope::PathCase;

    fn not_derived_merge_extent() -> Result<MergeExtent, Box<dyn std::error::Error>> {
        Ok(serde_json::from_value(json!({
            "status": "not_derived",
            "protection": [{"kind": "file", "path": "src/lib.rs"}],
        }))?)
    }

    #[test]
    fn a_protected_file_does_not_protect_its_complete_folder()
    -> Result<(), Box<dyn std::error::Error>> {
        let extent = not_derived_merge_extent()?;
        let protects_all = |kind: &str, path: &str| {
            serde_json::from_value::<ReservationScope>(json!({"kind": kind, "path": path}))
                .map(|scope| extent.protects_all(&scope, PathCase::Sensitive))
        };

        assert!(protects_all("file", "src/lib.rs")?);
        assert!(!protects_all("tree", "src")?);
        Ok(())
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
