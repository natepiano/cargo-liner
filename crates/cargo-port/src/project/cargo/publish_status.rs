use crate::project::CratesIoQuery;
use crate::project::ProjectName;

/// Publish policy, normalized from `Cargo.toml`'s `publish` field. Cargo
/// encodes three states: any-registry (omitted), never (`publish = false`),
/// and allowlisted (`publish = ["crates-io", ...]`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PublishPolicy {
    Any,
    Never,
    Registries(Vec<String>),
}

impl From<Option<&[String]>> for PublishPolicy {
    /// Cargo uses `None` in `Package::publish` to permit any registry.
    /// An empty list means `publish = false`. A nonempty list names the permitted registries.
    fn from(raw: Option<&[String]>) -> Self {
        match raw {
            None => Self::Any,
            Some([]) => Self::Never,
            Some(list) => Self::Registries(list.to_vec()),
        }
    }
}

/// Whether Cargo metadata says the package can be published.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PublishStatus {
    #[default]
    Publishable,
    NotPublishable,
}

impl PublishStatus {
    pub(crate) const fn crates_io_query(self, name: ProjectName<&str>) -> CratesIoQuery<'_> {
        match (self, name) {
            (Self::Publishable, ProjectName::Named(name)) => CratesIoQuery::NamedCrate(name),
            (Self::Publishable, ProjectName::Unnamed)
            | (Self::NotPublishable, ProjectName::Unnamed | ProjectName::Named(_)) => {
                CratesIoQuery::NotApplicable
            },
        }
    }
}

impl From<&PublishPolicy> for PublishStatus {
    fn from(policy: &PublishPolicy) -> Self {
        match policy {
            PublishPolicy::Never => Self::NotPublishable,
            PublishPolicy::Any | PublishPolicy::Registries(_) => Self::Publishable,
        }
    }
}
