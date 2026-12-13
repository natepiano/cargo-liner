use std::collections::HashSet;

use serde::Deserialize;
use serde::Serialize;

/// Whether a crates.io release group includes every publishable member of the
/// representative crate's root workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum WorkspaceMemberInclusion {
    Include,
    #[default]
    Exclude,
}

impl From<bool> for WorkspaceMemberInclusion {
    fn from(include: bool) -> Self {
        if include {
            Self::Include
        } else {
            Self::Exclude
        }
    }
}

impl From<WorkspaceMemberInclusion> for bool {
    fn from(inclusion: WorkspaceMemberInclusion) -> Self {
        matches!(inclusion, WorkspaceMemberInclusion::Include)
    }
}

/// Crates that publish one coordinated release represented by a single crate.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CratesIoReleaseGroupConfig {
    /// Crate whose version change produces the release toast.
    #[serde(default)]
    pub representative:    String,
    /// Toast label. Empty uses `representative`.
    #[serde(default)]
    pub label:             String,
    /// Include publishable members of a root workspace package named by
    /// `representative`.
    #[serde(default)]
    pub workspace_members: WorkspaceMemberInclusion,
    /// Exact additional crate names whose individual release toasts are
    /// represented by `representative`.
    #[serde(default)]
    pub members:           Vec<String>,
}

impl CratesIoReleaseGroupConfig {
    pub(crate) fn toast_label(&self) -> &str {
        if self.label.is_empty() {
            &self.representative
        } else {
            &self.label
        }
    }
}

/// crates.io release-notification settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, confique::Config, Serialize)]
pub struct CratesIoConfig {
    /// Groups of crates that publish together. Each group emits one release
    /// toast through its representative crate.
    #[config(default = [])]
    pub release_groups: Vec<CratesIoReleaseGroupConfig>,
}

pub(super) fn normalize_crates_io_release_groups(
    release_groups: &mut [CratesIoReleaseGroupConfig],
) -> Result<(), String> {
    let mut configured_crates = HashSet::new();

    for (group_index, release_group) in release_groups.iter_mut().enumerate() {
        let group_field = format!("crates_io.release_groups[{group_index}]");
        release_group.representative = normalize_crate_name(
            &release_group.representative,
            &format!("{group_field}.representative"),
        )?;
        if !configured_crates.insert(release_group.representative.clone()) {
            return Err(format!(
                "{}.representative duplicates crate `{}` from another release group",
                group_field, release_group.representative
            ));
        }

        release_group.label = release_group.label.trim().to_string();
        if release_group.label.is_empty() {
            release_group
                .label
                .clone_from(&release_group.representative);
        }

        for (member_index, member) in release_group.members.iter_mut().enumerate() {
            *member =
                normalize_crate_name(member, &format!("{group_field}.members[{member_index}]"))?;
            if !configured_crates.insert(member.clone()) {
                return Err(format!(
                    "{group_field}.members[{member_index}] duplicates crate `{member}` from a release group"
                ));
            }
        }

        if release_group.workspace_members == WorkspaceMemberInclusion::Exclude
            && release_group.members.is_empty()
        {
            return Err(format!(
                "{group_field} must enable workspace_members or list at least one member"
            ));
        }
    }

    Ok(())
}

fn normalize_crate_name(value: &str, field: &str) -> Result<String, String> {
    let name = value.trim();
    if name.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if !name
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return Err(format!("{field} must be a valid Cargo package name"));
    }
    Ok(name.to_string())
}
