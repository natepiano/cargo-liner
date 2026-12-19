use serde::Deserialize;
use serde_json::Value;

use super::support;
use crate::http::client::HttpClient;
use crate::http::client::HttpOutcome;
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

impl HttpClient {
    pub(super) async fn github_viewer_login_async(
        &self,
    ) -> HttpOutcome<Result<String, PullRequestUnavailableReason>> {
        if let Some(login) = self.cached_github_viewer_login() {
            return (Some(Ok(login)), None);
        }
        let (body, signal) = self.github_graphql_async("{ viewer { login } }").await;
        let Some(body) = body else {
            return (
                Some(Err(support::unavailable_reason_from_signal(signal))),
                signal,
            );
        };
        let login = match decode_viewer_login(&body) {
            Ok(login) => login,
            Err(reason) => return (Some(Err(reason)), signal),
        };
        self.store_github_viewer_login(&login);
        (Some(Ok(login)), signal)
    }
}

fn decode_viewer_login(body: &[u8]) -> Result<String, PullRequestUnavailableReason> {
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
