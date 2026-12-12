use super::HttpClient;
use super::HttpOutcome;
use super::ServiceKind;
use super::ServiceSignal;
use super::classify_network_error;
use crate::constants::GITHUB_API_BASE;
use crate::http::constants::ACCEPT_HEADER;
use crate::http::constants::AUTHORIZATION_HEADER;
use crate::http::constants::GITHUB_JSON_MEDIA_TYPE;
use crate::http::rate_limit;
use crate::http::rate_limit::GitHubRateLimit;

impl HttpClient {
    /// `HttpClient::fetch_rate_limit_async` fetches and stores the GitHub `/rate_limit` quotas.
    pub(super) async fn fetch_rate_limit_async(&self) -> HttpOutcome<GitHubRateLimit> {
        let url = Self::quota_url();
        self.fetch_rate_limit_from_url_async(&url).await
    }

    fn quota_url() -> String { format!("{GITHUB_API_BASE}/rate_limit") }

    async fn fetch_rate_limit_from_url_async(&self, url: &str) -> HttpOutcome<GitHubRateLimit> {
        let Some(token) = self.github_auth.token() else {
            return (None, None);
        };
        let response = match self
            .client
            .get(url)
            .header(AUTHORIZATION_HEADER, format!("Bearer {token}"))
            .header(ACCEPT_HEADER, GITHUB_JSON_MEDIA_TYPE)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => return (None, classify_network_error(ServiceKind::GitHub, &error)),
        };
        let reachable = Some(ServiceSignal::Reachable(ServiceKind::GitHub));
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                return (
                    None,
                    classify_network_error(ServiceKind::GitHub, &error).or(reachable),
                );
            },
        };
        let quotas = rate_limit::parse_rate_limit_response(&body).ok();
        if let Some(quotas) = quotas {
            self.github_quota_state.merge_observed(quotas);
        }
        (quotas, reachable)
    }

    /// `HttpClient::fetch_rate_limit` updates the shared quota cache on success.
    /// The `/rate_limit` endpoint uses no quota, so this refresh works during rate limiting.
    pub(crate) fn fetch_rate_limit(&self) -> HttpOutcome<GitHubRateLimit> {
        self.handle.block_on(self.fetch_rate_limit_async())
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io::Read;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::thread;

    use serde_json::json;
    use tokio::runtime::Handle;

    use super::HttpClient;
    use crate::http::client::connection;
    use crate::http::client::connection::ProxyPolicy;
    use crate::http::client::http_client::GithubViewerIdentity;
    use crate::http::github_auth::GithubAuth;
    use crate::http::rate_limit::GitHubRateLimit;
    use crate::http::rate_limit::RateLimitQuota;
    use crate::test_support;

    fn test_client(handle: &Handle) -> HttpClient {
        HttpClient {
            client:              connection::build_client(
                ProxyPolicy::Disabled,
                &crate::config::HttpConfig::default(),
            )
            .expect("build http client"),
            github_auth:         GithubAuth::Unauthenticated,
            github_viewer_login: Arc::new(Mutex::new(GithubViewerIdentity::Unresolved)),
            github_quota_state:  Arc::default(),
            handle:              handle.clone(),
            retry_timeout:       crate::config::HttpConfig::default().retry(),
        }
    }

    #[test]
    fn quota_refresh_keeps_cached_buckets_when_replies_omit_them() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind quota listener");
        let addr = listener.local_addr().expect("read quota listener address");
        let replies = [
            (
                "200 OK",
                json!({"resources": {
                    "core": {"limit": 5000, "used": 261, "remaining": 4739, "reset": 1234},
                    "graphql": {"limit": 5000, "used": 179, "remaining": 4821, "reset": 5678}
                }}),
            ),
            (
                "500 Internal Server Error",
                json!({"message": "Internal Server Error"}),
            ),
            (
                "200 OK",
                json!({"resources": {
                    "core": {"limit": 5000, "used": 262, "remaining": 4738, "reset": 1234}
                }}),
            ),
            (
                "200 OK",
                json!({"resources": {
                    "graphql": {"limit": 5000, "used": 180, "remaining": 4820, "reset": 5678}
                }}),
            ),
        ];
        let server = thread::spawn(move || {
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().expect("accept quota request");
                let mut buffer = [0_u8; 4096];
                let size = stream.read(&mut buffer).expect("read quota request");
                assert!(buffer[..size].starts_with(b"GET /rate_limit HTTP/1.1\r\n"));
                let body = body.to_string();
                write!(stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ).expect("write quota response");
            }
        });
        let runtime = test_support::test_runtime();
        let mut client = test_client(runtime.handle());
        client.github_auth = GithubAuth::Authenticated("quota-test".to_string());
        let url = format!("http://{addr}/rate_limit");
        let mut snapshots = Vec::new();
        for _ in 0..4 {
            runtime.block_on(client.fetch_rate_limit_from_url_async(&url));
            snapshots.push(client.rate_limit());
        }
        server.join().expect("join quota server");
        let initial = GitHubRateLimit {
            core:    Some(RateLimitQuota {
                limit:     5000,
                used:      261,
                remaining: 4739,
                reset_at:  Some(1234),
            }),
            graphql: Some(RateLimitQuota {
                limit:     5000,
                used:      179,
                remaining: 4821,
                reset_at:  Some(5678),
            }),
        };
        assert_eq!(snapshots[0], initial);
        assert_eq!(
            snapshots[1], initial,
            "error reply must retain both buckets"
        );
        let refreshed_core = RateLimitQuota {
            used: 262,
            remaining: 4738,
            ..initial.core.expect("observed core quota")
        };
        assert_eq!(
            snapshots[2],
            GitHubRateLimit {
                core: Some(refreshed_core),
                ..initial
            }
        );
        assert_eq!(
            snapshots[3],
            GitHubRateLimit {
                core:    Some(refreshed_core),
                graphql: Some(RateLimitQuota {
                    used: 180,
                    remaining: 4820,
                    ..initial.graphql.expect("observed GraphQL quota")
                }),
            }
        );
    }
}
