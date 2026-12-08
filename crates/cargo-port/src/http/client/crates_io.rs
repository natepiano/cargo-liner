use super::HttpClient;
use super::HttpOutcome;
use super::ServiceKind;
use super::ServiceSignal;
use super::classify_network_error;
use crate::constants::CRATES_IO_API_BASE;
use crate::constants::CRATES_IO_USER_AGENT;
use crate::http::constants::CRATES_IO_CRATE_KEY;
use crate::http::constants::USER_AGENT_HEADER;
use crate::http::crates_io;
use crate::project::CratesIoRelease;

impl HttpClient {
    pub(crate) async fn fetch_crates_io_info_async(
        &self,
        crate_name: &str,
    ) -> HttpOutcome<CratesIoRelease> {
        let url = format!("{CRATES_IO_API_BASE}/crates/{crate_name}");
        let response = match self
            .client
            .get(&url)
            .header(USER_AGENT_HEADER, CRATES_IO_USER_AGENT)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return (None, classify_network_error(ServiceKind::CratesIo, &error));
            },
        };
        // Return `ServiceSignal::RateLimited(ServiceKind::CratesIo)` for HTTP 429.
        // This lets service recovery pause, probe and fetch missing versions again.
        // Without this check, `crates_io_info_from_crate` could return no version
        // while `fetch_crates_io_info_async` reports `ServiceSignal::Reachable`.
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return (
                None,
                Some(ServiceSignal::RateLimited(ServiceKind::CratesIo)),
            );
        }
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                return (
                    None,
                    classify_network_error(ServiceKind::CratesIo, &error)
                        .or(Some(ServiceSignal::Reachable(ServiceKind::CratesIo))),
                );
            },
        };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return (None, Some(ServiceSignal::Reachable(ServiceKind::CratesIo)));
        };
        let Some(krate) = json.get(CRATES_IO_CRATE_KEY) else {
            return (None, Some(ServiceSignal::Reachable(ServiceKind::CratesIo)));
        };
        (
            crates_io::crates_io_info_from_crate(krate),
            Some(ServiceSignal::Reachable(ServiceKind::CratesIo)),
        )
    }

    /// Fetch crates.io info (sync wrapper).
    pub(crate) fn fetch_crates_io_info(&self, crate_name: &str) -> HttpOutcome<CratesIoRelease> {
        self.handle
            .block_on(self.fetch_crates_io_info_async(crate_name))
    }
}
