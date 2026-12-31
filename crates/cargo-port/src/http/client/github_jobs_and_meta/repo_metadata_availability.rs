use serde_json::Value;

use crate::http::constants::GITHUB_GRAPHQL_DESCRIPTION_KEY;
use crate::http::constants::GITHUB_GRAPHQL_REPO_KEY;
use crate::http::constants::GITHUB_GRAPHQL_STARGAZER_COUNT_KEY;

#[derive(Clone)]
pub(crate) enum RepositoryDescription {
    NotProvided,
    Text(String),
}

impl From<Option<&str>> for RepositoryDescription {
    fn from(description: Option<&str>) -> Self {
        match description {
            None | Some("") => Self::NotProvided,
            Some(text) => Self::Text(text.to_string()),
        }
    }
}

impl From<RepositoryDescription> for Option<String> {
    fn from(description: RepositoryDescription) -> Self {
        match description {
            RepositoryDescription::NotProvided => None,
            RepositoryDescription::Text(text) => Some(text),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) enum RepoMetadataAvailability {
    Loaded {
        stars:       u64,
        description: RepositoryDescription,
    },
    #[default]
    Unavailable,
}

pub(super) fn decode_repo_metadata(data: &Value) -> RepoMetadataAvailability {
    // Read the repository metadata from `GITHUB_GRAPHQL_REPO_KEY`.
    data.get(GITHUB_GRAPHQL_REPO_KEY)
        .and_then(|r| {
            let stars = r.get(GITHUB_GRAPHQL_STARGAZER_COUNT_KEY)?.as_u64()?;
            let description = RepositoryDescription::from(
                r.get(GITHUB_GRAPHQL_DESCRIPTION_KEY)
                    .and_then(Value::as_str),
            );
            Some(RepoMetadataAvailability::Loaded { stars, description })
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::RepoMetadataAvailability;
    use super::RepositoryDescription;
    use super::decode_repo_metadata;

    #[test]
    fn repository_description_preserves_nonempty_text() {
        for (input, expected) in [
            (None, None),
            (Some(""), None),
            (Some("   "), Some("   ")),
            (Some("Build results"), Some("Build results")),
        ] {
            let description = RepositoryDescription::from(input);
            assert_eq!(Option::<String>::from(description).as_deref(), expected);
        }
    }

    #[test]
    fn loads_stars_and_description() {
        let metadata = decode_repo_metadata(&json!({
            "repo": {"stargazerCount": 17, "description": "Build results"}
        }));
        assert!(matches!(
            metadata,
            RepoMetadataAvailability::Loaded { stars: 17, description: RepositoryDescription::Text(text) }
                if text == "Build results"
        ));
    }

    #[test]
    fn reports_missing_repository_metadata() {
        assert!(matches!(
            decode_repo_metadata(&json!({})),
            RepoMetadataAvailability::Unavailable
        ));
    }
}
