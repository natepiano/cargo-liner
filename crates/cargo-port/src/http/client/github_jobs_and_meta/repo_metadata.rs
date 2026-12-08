use serde_json::Value;

use crate::http::constants::GITHUB_GRAPHQL_DESCRIPTION_KEY;
use crate::http::constants::GITHUB_GRAPHQL_REPO_KEY;
use crate::http::constants::GITHUB_GRAPHQL_STARGAZER_COUNT_KEY;
use crate::project::RepositoryDescription;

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
            let description = r
                .get(GITHUB_GRAPHQL_DESCRIPTION_KEY)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or(RepositoryDescription::NotProvided, |text| {
                    RepositoryDescription::Text(text.to_string())
                });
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
