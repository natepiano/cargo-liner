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
    fn from(workspace_member_inclusion: WorkspaceMemberInclusion) -> Self {
        matches!(
            workspace_member_inclusion,
            WorkspaceMemberInclusion::Include
        )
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
    crates_io_release_group_configs: &mut [CratesIoReleaseGroupConfig],
) -> Result<(), String> {
    let mut configured_crates = HashSet::new();

    for (group_index, crates_io_release_group_config) in
        crates_io_release_group_configs.iter_mut().enumerate()
    {
        let group_field = format!("crates_io.release_groups[{group_index}]");
        crates_io_release_group_config.representative = normalize_crate_name(
            &crates_io_release_group_config.representative,
            &format!("{group_field}.representative"),
        )?;
        if !configured_crates.insert(crates_io_release_group_config.representative.clone()) {
            return Err(format!(
                "{}.representative duplicates crate `{}` from another release group",
                group_field, crates_io_release_group_config.representative
            ));
        }

        crates_io_release_group_config.label =
            crates_io_release_group_config.label.trim().to_string();
        if crates_io_release_group_config.label.is_empty() {
            crates_io_release_group_config
                .label
                .clone_from(&crates_io_release_group_config.representative);
        }

        for (member_index, member) in crates_io_release_group_config
            .members
            .iter_mut()
            .enumerate()
        {
            *member =
                normalize_crate_name(member, &format!("{group_field}.members[{member_index}]"))?;
            if !configured_crates.insert(member.clone()) {
                return Err(format!(
                    "{group_field}.members[{member_index}] duplicates crate `{member}` from a release group"
                ));
            }
        }

        if crates_io_release_group_config.workspace_members == WorkspaceMemberInclusion::Exclude
            && crates_io_release_group_config.members.is_empty()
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

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use crate::config::CargoPortConfig;
    use crate::config::WorkspaceMemberInclusion;

    #[test]
    fn crates_io_release_groups_parse_and_normalize() {
        let table = toml::from_str::<toml::Table>(
            "[[crates_io.release_groups]]\n\
             representative = \" bevy \"\n\
             workspace_members = true\n\
             members = [\" bevy-mobile \"]\n",
        )
        .expect("table");

        let cargo_port_config = CargoPortConfig::from_table(&table).expect("config from table");
        let release_group = &cargo_port_config.crates_io.release_groups[0];

        assert_eq!(release_group.representative, "bevy");
        assert_eq!(release_group.label, "bevy");
        assert_eq!(
            release_group.workspace_members,
            WorkspaceMemberInclusion::Include
        );
        assert_eq!(release_group.members, vec!["bevy-mobile"]);
    }

    #[test]
    fn crates_io_release_groups_reject_duplicate_crate_membership() {
        let table = toml::from_str::<toml::Table>(
            "[[crates_io.release_groups]]\n\
             representative = \"bevy\"\n\
             members = [\"bevy_ecs\"]\n\
             [[crates_io.release_groups]]\n\
             representative = \"other\"\n\
             members = [\"bevy_ecs\"]\n",
        )
        .expect("table");

        let err = CargoPortConfig::from_table(&table).expect_err("duplicate crate membership");

        assert!(err.contains("duplicates crate `bevy_ecs`"));
    }

    #[test]
    fn crates_io_release_groups_reject_a_representative_without_members() {
        let table = toml::from_str::<toml::Table>(
            "[[crates_io.release_groups]]\nrepresentative = \"bevy\"\n",
        )
        .expect("table");

        let err = CargoPortConfig::from_table(&table).expect_err("inactive release group");

        assert!(err.contains("must enable workspace_members or list at least one member"));
    }
}
