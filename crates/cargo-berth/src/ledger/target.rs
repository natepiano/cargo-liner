//! The branch selected for a reservation when it is acquired.

use std::borrow::Cow;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::io;
use std::path::Path;
use std::str::FromStr;

use schemars::JsonSchema;
use schemars::Schema;
use schemars::SchemaGenerator;
use serde::Deserialize;
use serde::Serialize;

use super::FullRefName;
use crate::git;
use crate::git::GitError;
use crate::git::LocalTargetUpstream;
use crate::git::OperationObjectReader;
use crate::git::ReferenceLookup;

/// A local branch into which reserved work integrates.
#[derive(Clone, Debug, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub(crate) struct IntegrationTarget(FullRefName);

impl<'de> Deserialize<'de> for IntegrationTarget {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let reference = String::deserialize(deserializer)?;
        if !reference.starts_with("refs/heads/") {
            return Err(serde::de::Error::custom(
                "integration target must be a local branch ref",
            ));
        }
        Self::from_branch_argument(&reference).map_err(serde::de::Error::custom)
    }
}

impl IntegrationTarget {
    /// Parse a short local branch name or its complete local ref.
    pub(crate) fn from_branch_argument(value: &str) -> Result<Self, TargetArgumentRejection> {
        let branch = value.strip_prefix("refs/heads/").unwrap_or(value);
        if branch.starts_with("refs/") || branch.is_empty() {
            return Err(TargetArgumentRejection::NotLocalBranch(value.to_owned()));
        }
        let reference = FullRefName::from_str(&format!("refs/heads/{branch}"))
            .map_err(|_| TargetArgumentRejection::InvalidBranchName(value.to_owned()))?;
        Ok(Self(reference))
    }

    /// The complete local ref.
    pub(crate) const fn reference(&self) -> &FullRefName { &self.0 }

    /// Read upstream authorship evidence; the recorded target remains the local branch identity.
    pub(crate) fn local_upstream(
        &self,
        objects: &OperationObjectReader,
    ) -> Result<LocalTargetUpstream, GitError> {
        git::local_target_upstream(objects, self.short_name())
    }

    /// The local branch name without `refs/heads/`.
    pub(crate) fn short_name(&self) -> &str {
        self.0
            .as_str()
            .strip_prefix("refs/heads/")
            .unwrap_or_default()
    }

    /// Whether the `branch.<name>.cargoBerthTarget` setting of `branch` names this target.
    pub(crate) fn is_setting_of(&self, common_git_directory: &Path, branch: &str) -> bool {
        branch_target_setting(common_git_directory, branch)
            .ok()
            .flatten()
            .is_some_and(|setting| {
                Self::from_branch_argument(&setting).is_ok_and(|target| target == *self)
            })
    }

    /// Select the branch that judges a reservation after a target ref disappears.
    pub(crate) fn judging_branch<'target>(
        &'target self,
        repository_root: &Path,
        repository_trunk: &'target Self,
    ) -> Result<ReservationJudgingBranch<'target>, GitError> {
        if self == repository_trunk {
            return Ok(ReservationJudgingBranch::RepositoryTrunk(repository_trunk));
        }
        match git::reference_lookup(repository_root, self.reference().as_str())? {
            ReferenceLookup::Present(_) => Ok(ReservationJudgingBranch::ReservationTarget(self)),
            ReferenceLookup::Missing => Ok(ReservationJudgingBranch::MissingTargetFallback(
                repository_trunk,
            )),
        }
    }
}

/// The local branch whose proof ref currently judges a reservation's integration evidence.
#[derive(Clone, Copy)]
pub(crate) enum ReservationJudgingBranch<'target> {
    RepositoryTrunk(&'target IntegrationTarget),
    ReservationTarget(&'target IntegrationTarget),
    MissingTargetFallback(&'target IntegrationTarget),
}

impl<'target> ReservationJudgingBranch<'target> {
    pub(crate) const fn target(&self) -> &'target IntegrationTarget {
        match self {
            Self::RepositoryTrunk(target)
            | Self::ReservationTarget(target)
            | Self::MissingTargetFallback(target) => target,
        }
    }
}

/// Why a target argument cannot name a local branch.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum TargetArgumentRejection {
    NotLocalBranch(String),
    InvalidBranchName(String),
}

impl Display for TargetArgumentRejection {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotLocalBranch(argument) => {
                write!(formatter, "target `{argument}` is not a local branch")
            },
            Self::InvalidBranchName(argument) => {
                write!(formatter, "target `{argument}` is not a valid local branch")
            },
        }
    }
}

impl Error for TargetArgumentRejection {}

/// The input that selected a claim's integration branch.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TargetSource {
    /// An explicit `claim --target` or `retarget --target` argument.
    ClaimArgument,
    /// The claimant's `branch.<name>.cargoBerthTarget` setting.
    BranchConfiguration,
    /// Repository policy supplied the default.
    RepositoryTrunk,
}

/// A target selected when a claim was appended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClaimTarget {
    pub(crate) target: IntegrationTarget,
    pub(crate) source: TargetSource,
    selection:         TargetSelectionOutcome,
}

/// Whether automatic target selection used the requested branch.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum TargetSelectionOutcome {
    Selected,
    FellBack(TargetFallback),
}

impl TargetSelectionOutcome {
    pub(crate) fn wire_fallback(&self) -> Option<TargetFallback> {
        match self {
            Self::Selected => None,
            Self::FellBack(fallback) => Some(fallback.clone()),
        }
    }
}

#[derive(Deserialize, JsonSchema, Serialize)]
struct ClaimTargetWire {
    target:   IntegrationTarget,
    source:   TargetSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fallback: Option<TargetFallback>,
}

impl Serialize for ClaimTarget {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ClaimTargetWire {
            target:   self.target.clone(),
            source:   self.source,
            fallback: self.fallback().wire_fallback(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ClaimTarget {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = ClaimTargetWire::deserialize(deserializer)?;
        Ok(Self {
            target:    wire.target,
            source:    wire.source,
            selection: wire.fallback.map_or(
                TargetSelectionOutcome::Selected,
                TargetSelectionOutcome::FellBack,
            ),
        })
    }
}

impl JsonSchema for ClaimTarget {
    fn schema_name() -> Cow<'static, str> { "ClaimTarget".into() }
    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        ClaimTargetWire::json_schema(generator)
    }
}

impl ClaimTarget {
    /// Only a missing branch permits the fallback after a Git lookup.
    pub(crate) fn cover_parent(
        common: &Path,
        branch: &IntegrationTarget,
        trunk: &IntegrationTarget,
        resolves: impl FnOnce(&IntegrationTarget) -> Result<bool, GitError>,
    ) -> Result<Self, String> {
        let setting = branch_target_setting(common, branch.short_name())
            .map_err(|error| format!("Cannot read {}. {error}", common.join("config").display()))?;
        select_target(
            Some(branch.reference()),
            TargetSelectionRequest::AutomaticAcquisition,
            trunk,
            setting,
            |target| resolves(target).map_err(|error| TargetRefusal::Read(error.to_string())),
        )
        .map_err(|error| error.message())
    }

    pub(crate) const fn fallback(&self) -> &TargetSelectionOutcome { &self.selection }
}

/// An invalid branch setting replaced by the repository trunk during automatic acquisition.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct TargetFallback {
    requested: String,
    reason:    TargetFallbackReason,
}

/// Why an automatically selected branch setting could not be used.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TargetFallbackReason {
    OwnBranch,
    Unresolved,
}

/// How a claim selects its integration branch.
#[derive(Clone, Copy)]
pub(crate) enum TargetSelectionRequest<'a> {
    ExplicitClaimWithArgument(&'a str),
    ExplicitClaimFromBranch,
    AutomaticAcquisition,
}

/// An explicit target that cannot be recorded.
#[derive(Debug)]
pub(crate) enum TargetRefusal {
    OwnBranch(String),
    Unresolved(String),
    InvalidArgument(TargetArgumentRejection),
    Read(String),
}

impl TargetRefusal {
    pub(crate) fn unresolved(requested: &str) -> Self { Self::Unresolved(requested.to_owned()) }

    pub(crate) fn own_branch(requested: &str) -> Self { Self::OwnBranch(requested.to_owned()) }

    pub(crate) const fn invalid_argument(reason: TargetArgumentRejection) -> Self {
        Self::InvalidArgument(reason)
    }

    pub(crate) fn message(&self) -> String {
        let reason = match self {
            Self::OwnBranch(requested) => {
                format!("target `{requested}` is the claimant's own branch")
            },
            Self::Unresolved(requested) => {
                format!("target `{requested}` does not resolve to a local branch")
            },
            Self::InvalidArgument(reason) => reason.to_string(),
            Self::Read(error) => return error.clone(),
        };
        format!("{reason}. Run `git branch --list` to select another local branch.")
    }
}

/// Read the last matching branch setting from the common git configuration file.
fn branch_target_setting(common_git_directory: &Path, branch: &str) -> io::Result<Option<String>> {
    let contents = fs::read_to_string(common_git_directory.join("config"))?;
    Ok(branch_target_from_config_text(&contents, branch))
}

fn branch_target_from_config_text(contents: &str, branch: &str) -> Option<String> {
    let mut matching_section = false;
    let mut selected = None;
    for line in contents.lines() {
        let mut quoted = false;
        let mut escaped = false;
        let comment_start = line.char_indices().find_map(|(index, character)| {
            if escaped {
                escaped = false;
            } else if character == '\\' && quoted {
                escaped = true;
            } else if character == '"' {
                quoted = !quoted;
            } else if !quoted && matches!(character, '#' | ';') {
                return Some(index);
            }
            None
        });
        let line = line[..comment_start.unwrap_or(line.len())].trim();
        if line.starts_with('[') && line.ends_with(']') {
            let section = &line[1..line.len() - 1];
            matching_section = section
                .strip_prefix("branch \"")
                .and_then(|subsection| subsection.strip_suffix('"'))
                .is_some_and(|subsection| subsection == branch);
            continue;
        }
        if matching_section
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("cargoBerthTarget")
        {
            selected = Some(value.trim().trim_matches('"').to_owned());
        }
    }
    selected
}

/// Select a branch, checking that it differs from the claimant and resolves locally.
pub(crate) fn resolve_claim_target(
    common_git_directory: &Path,
    claimant_branch: Option<&FullRefName>,
    request: TargetSelectionRequest<'_>,
    repository_trunk: &IntegrationTarget,
    resolves: impl Fn(&IntegrationTarget) -> bool,
) -> Result<ClaimTarget, TargetRefusal> {
    let setting = match request {
        TargetSelectionRequest::ExplicitClaimWithArgument(_) => None,
        TargetSelectionRequest::ExplicitClaimFromBranch
        | TargetSelectionRequest::AutomaticAcquisition => claimant_branch.and_then(|branch| {
            branch_target_setting(
                common_git_directory,
                branch.as_str().trim_start_matches("refs/heads/"),
            )
            .ok()
            .flatten()
        }),
    };
    select_target(
        claimant_branch,
        request,
        repository_trunk,
        setting,
        |target| Ok(resolves(target)),
    )
}

fn select_target(
    claimant_branch: Option<&FullRefName>,
    request: TargetSelectionRequest<'_>,
    repository_trunk: &IntegrationTarget,
    setting: Option<String>,
    resolves: impl FnOnce(&IntegrationTarget) -> Result<bool, TargetRefusal>,
) -> Result<ClaimTarget, TargetRefusal> {
    let (requested, source) =
        if let TargetSelectionRequest::ExplicitClaimWithArgument(argument) = request {
            (argument.to_owned(), TargetSource::ClaimArgument)
        } else if let Some(setting) = setting {
            (setting, TargetSource::BranchConfiguration)
        } else {
            return Ok(ClaimTarget {
                target:    repository_trunk.clone(),
                source:    TargetSource::RepositoryTrunk,
                selection: TargetSelectionOutcome::Selected,
            });
        };
    let target = IntegrationTarget::from_branch_argument(&requested);
    let reason = match &target {
        Ok(target) if claimant_branch == Some(target.reference()) => {
            Some(TargetFallbackReason::OwnBranch)
        },
        Ok(target) => (!resolves(target)?).then_some(TargetFallbackReason::Unresolved),
        Err(_) => Some(TargetFallbackReason::Unresolved),
    };
    match reason {
        Some(reason) if matches!(request, TargetSelectionRequest::AutomaticAcquisition) => {
            Ok(ClaimTarget {
                target:    repository_trunk.clone(),
                source:    TargetSource::RepositoryTrunk,
                selection: TargetSelectionOutcome::FellBack(TargetFallback { requested, reason }),
            })
        },
        Some(reason) => match target {
            Err(argument_rejection) => Err(TargetRefusal::invalid_argument(argument_rejection)),
            Ok(_) => Err(match reason {
                TargetFallbackReason::OwnBranch => TargetRefusal::own_branch(&requested),
                TargetFallbackReason::Unresolved => TargetRefusal::unresolved(&requested),
            }),
        },
        None => target
            .map_err(|_| TargetRefusal::unresolved(&requested))
            .map(|target| ClaimTarget {
                target,
                source,
                selection: TargetSelectionOutcome::Selected,
            }),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;

    use super::ClaimTarget;
    use super::GitError;
    use super::IntegrationTarget;
    use super::TargetArgumentRejection;
    use super::TargetFallback;
    use super::TargetFallbackReason;
    use super::TargetSelectionOutcome;
    use super::TargetSelectionRequest;
    use super::TargetSource;
    use super::branch_target_from_config_text;
    use super::resolve_claim_target;

    #[test]
    fn branch_setting_ignores_comments_outside_quotes() {
        let config =
            "[branch \"lane\"] # section note\n cargoBerthTarget = integration # value note\n";
        assert_eq!(
            branch_target_from_config_text(config, "lane").as_deref(),
            Some("integration")
        );
        let config =
            "[branch \"lane\"] ; section note\n cargoBerthTarget = \"feat#1\" ; value note\n";
        assert_eq!(
            branch_target_from_config_text(config, "lane").as_deref(),
            Some("feat#1")
        );
    }

    #[test]
    fn explicit_target_refuses_invalid_setting_while_automatic_acquisition_falls_back()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        std::fs::write(
            directory.path().join("config"),
            "[branch \"lane\"]\n cargoBerthTarget = missing\n",
        )?;
        let claimant = "refs/heads/lane"
            .parse()
            .map_err(|_| io::Error::other("branch ref"))?;
        let trunk = IntegrationTarget::from_branch_argument("main").map_err(io::Error::other)?;
        let Err(refusal) = resolve_claim_target(
            directory.path(),
            Some(&claimant),
            TargetSelectionRequest::ExplicitClaimFromBranch,
            &trunk,
            |_| false,
        ) else {
            return Err(io::Error::other("explicit claim accepted unresolved target").into());
        };
        assert_eq!(
            refusal.message(),
            "target `missing` does not resolve to a local branch. Run `git branch --list` to select another local branch."
        );
        let automatic = resolve_claim_target(
            directory.path(),
            Some(&claimant),
            TargetSelectionRequest::AutomaticAcquisition,
            &trunk,
            |_| false,
        )
        .map_err(|error| io::Error::other(error.message()))?;
        assert_eq!(automatic.target, trunk);
        let lane = IntegrationTarget::from_branch_argument("lane").map_err(io::Error::other)?;
        let fallback = ClaimTarget::cover_parent(directory.path(), &lane, &trunk, |_| Ok(false))?;
        assert_eq!(fallback, automatic);
        let failed = ClaimTarget::cover_parent(directory.path(), &lane, &trunk, |_| {
            Err(GitError::RepositoryReadFailed {
                activity:   "read the parent",
                diagnostic: "failed".to_owned(),
            })
        });
        assert!(failed.is_err());
        fs::remove_file(directory.path().join("config"))?;
        assert!(ClaimTarget::cover_parent(directory.path(), &lane, &trunk, |_| Ok(false)).is_err());
        assert!(matches!(
            automatic.fallback(),
            TargetSelectionOutcome::FellBack(_)
        ));
        Ok(())
    }

    #[test]
    fn branch_setting_uses_exact_subsection_and_last_case_insensitive_key() {
        let config = "[branch \"lane-other\"]\n cargoBerthTarget = wrong\n[branch \"lane\"]\n CargoBerthTarget = \"integration\"\n cargoberthtarget = final\n[branch \"else\"]\n cargoBerthTarget = wrong\n";
        assert_eq!(
            branch_target_from_config_text(config, "lane").as_deref(),
            Some("final")
        );
        assert_eq!(branch_target_from_config_text(config, "missing"), None);
    }

    #[test]
    fn claim_target_fallback_is_semantic_while_wire_field_stays_optional()
    -> Result<(), Box<dyn std::error::Error>> {
        let target = IntegrationTarget::from_branch_argument("main")?;
        let selected = ClaimTarget {
            target:    target.clone(),
            source:    TargetSource::RepositoryTrunk,
            selection: TargetSelectionOutcome::Selected,
        };
        let selected_json = serde_json::to_value(&selected)?;
        assert!(selected_json.get("fallback").is_none());
        assert!(matches!(
            selected.fallback(),
            TargetSelectionOutcome::Selected
        ));

        let fell_back = ClaimTarget {
            target,
            source: TargetSource::BranchConfiguration,
            selection: TargetSelectionOutcome::FellBack(TargetFallback {
                requested: "missing".to_owned(),
                reason:    TargetFallbackReason::Unresolved,
            }),
        };
        let wire = serde_json::to_value(&fell_back)?;
        assert_eq!(wire["fallback"]["requested"], "missing");
        let replayed: ClaimTarget = serde_json::from_value(wire)?;
        assert!(matches!(
            replayed.fallback(),
            TargetSelectionOutcome::FellBack(_)
        ));
        Ok(())
    }

    #[test]
    fn target_argument_accepts_only_local_branches() {
        assert_eq!(
            IntegrationTarget::from_branch_argument("integration")
                .map(|target| target.short_name().to_owned()),
            Ok("integration".to_owned())
        );
        assert_eq!(
            IntegrationTarget::from_branch_argument("refs/heads/integration")
                .map(|target| target.short_name().to_owned()),
            Ok("integration".to_owned())
        );
        assert!(
            IntegrationTarget::from_branch_argument("refs/remotes/origin/integration").is_err()
        );
        assert!(
            serde_json::from_str::<IntegrationTarget>("\"refs/remotes/origin/integration\"")
                .is_err()
        );
    }

    #[test]
    fn malformed_target_arguments_keep_their_rejection_reason() {
        assert_eq!(
            IntegrationTarget::from_branch_argument("refs/tags/v1"),
            Err(TargetArgumentRejection::NotLocalBranch(
                "refs/tags/v1".to_owned()
            ))
        );
        assert_eq!(
            IntegrationTarget::from_branch_argument("bad branch"),
            Err(TargetArgumentRejection::InvalidBranchName(
                "bad branch".to_owned()
            ))
        );
    }
}
