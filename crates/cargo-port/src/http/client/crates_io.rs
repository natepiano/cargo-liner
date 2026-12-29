use serde_json::Value;

use super::HttpClient;
use super::HttpOutcome;
use super::ServiceKind;
use super::ServiceSignal;
use super::classify_network_error;
use crate::constants::CRATES_IO_API_BASE;
use crate::constants::CRATES_IO_USER_AGENT;
use crate::http::constants::CRATES_IO_CRATE_KEY;
use crate::http::constants::CRATES_IO_DOWNLOADS_KEY;
use crate::http::constants::CRATES_IO_MAX_STABLE_VERSION_KEY;
use crate::http::constants::CRATES_IO_MAX_VERSION_KEY;
use crate::http::constants::USER_AGENT_HEADER;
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
        // Without this check, `fetch_crates_io_info_async` could report
        // `ServiceSignal::Reachable` without a version after HTTP 429.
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
        let release = match ReleaseConversion::from(krate) {
            ReleaseConversion::Complete(release) => Some(release),
            ReleaseConversion::MissingVersion | ReleaseConversion::MissingDownloadCount => None,
        };
        (
            release,
            Some(ServiceSignal::Reachable(ServiceKind::CratesIo)),
        )
    }

    /// Fetch crates.io info (sync wrapper).
    pub(crate) fn fetch_crates_io_info(&self, crate_name: &str) -> HttpOutcome<CratesIoRelease> {
        self.handle
            .block_on(self.fetch_crates_io_info_async(crate_name))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ReleaseConversion {
    Complete(CratesIoRelease),
    MissingVersion,
    MissingDownloadCount,
}

impl From<&Value> for ReleaseConversion {
    fn from(krate: &Value) -> Self {
        let Some(downloads) = krate.get(CRATES_IO_DOWNLOADS_KEY).and_then(Value::as_u64) else {
            return Self::MissingDownloadCount;
        };
        let stable = krate
            .get(CRATES_IO_MAX_STABLE_VERSION_KEY)
            .and_then(Value::as_str);
        let newest = krate.get(CRATES_IO_MAX_VERSION_KEY).and_then(Value::as_str);
        CratesIoRelease::from_versions(stable, newest, downloads)
            .map_or(Self::MissingVersion, Self::Complete)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::CratesIoRelease;
    use super::ReleaseConversion;

    #[test]
    fn stable_with_newer_prerelease_returns_both() {
        let krate = serde_json::json!({
            "max_stable_version": "0.20.2",
            "max_version": "0.21.0-rc.2",
            "downloads": 663,
        });
        assert_eq!(
            ReleaseConversion::from(&krate),
            ReleaseConversion::Complete(CratesIoRelease {
                version:    "0.20.2".to_string(),
                prerelease: Some("0.21.0-rc.2".to_string()),
                downloads:  663,
            })
        );
    }

    #[test]
    fn stable_without_newer_prerelease_omits_prerelease() {
        let krate = serde_json::json!({
            "max_stable_version": "1.2.3",
            "max_version": "1.2.3",
            "downloads": 10,
        });
        assert_eq!(
            ReleaseConversion::from(&krate),
            ReleaseConversion::Complete(CratesIoRelease {
                version:    "1.2.3".to_string(),
                prerelease: None,
                downloads:  10,
            })
        );
    }

    #[test]
    fn only_prereleases_shows_newest_as_version() {
        let krate = serde_json::json!({
            "max_stable_version": serde_json::Value::Null,
            "max_version": "0.1.0-alpha.1",
            "downloads": 5,
        });
        assert_eq!(
            ReleaseConversion::from(&krate),
            ReleaseConversion::Complete(CratesIoRelease {
                version:    "0.1.0-alpha.1".to_string(),
                prerelease: None,
                downloads:  5,
            })
        );
    }

    #[test]
    fn incomplete_release_does_not_invent_download_count() {
        for downloads in [Value::Null, serde_json::json!("unknown")] {
            let krate = serde_json::json!({
                "max_stable_version": "1.2.3",
                "downloads": downloads,
            });
            assert_eq!(
                ReleaseConversion::from(&krate),
                ReleaseConversion::MissingDownloadCount
            );
        }
        let krate = serde_json::json!({ "max_stable_version": "1.2.3" });
        assert_eq!(
            ReleaseConversion::from(&krate),
            ReleaseConversion::MissingDownloadCount
        );
    }

    #[test]
    fn zero_downloads_is_a_real_release_value() {
        let krate = serde_json::json!({ "max_stable_version": "1.2.3", "downloads": 0 });
        assert_eq!(
            ReleaseConversion::from(&krate),
            ReleaseConversion::Complete(CratesIoRelease {
                version:    "1.2.3".to_string(),
                prerelease: None,
                downloads:  0,
            })
        );
    }

    #[test]
    fn no_versions_reports_missing_version() {
        let krate = serde_json::json!({ "downloads": 0 });
        assert_eq!(
            ReleaseConversion::from(&krate),
            ReleaseConversion::MissingVersion
        );
    }
}
