use serde::Deserialize;
use serde_json::Value;

use crate::project::PullRequestUnavailableReason;

#[derive(Deserialize)]
struct GqlViewer {
    login: String,
}

#[derive(Deserialize)]
struct GqlViewerData {
    viewer: GqlViewer,
}

#[derive(Deserialize)]
struct GqlViewerResponse {
    data:   Option<GqlViewerData>,
    errors: Option<Vec<Value>>,
}

pub(in crate::http::client) fn decode_viewer_login(
    body: &[u8],
) -> Result<String, PullRequestUnavailableReason> {
    let Ok(gql_viewer_response) = serde_json::from_slice::<GqlViewerResponse>(body) else {
        return Err(PullRequestUnavailableReason::GraphQlError);
    };
    if gql_viewer_response
        .errors
        .as_ref()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(PullRequestUnavailableReason::Forbidden);
    }
    let Some(login) = gql_viewer_response.data.map(|data| data.viewer.login) else {
        return Err(PullRequestUnavailableReason::GraphQlError);
    };
    Ok(login)
}
