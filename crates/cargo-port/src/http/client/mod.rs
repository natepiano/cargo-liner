mod connection;
mod http_client;
mod service_signal;

pub(super) use http_client::GithubViewerIdentity;
pub(crate) use http_client::HttpClient;
pub(super) use service_signal::HttpOutcome;
pub(crate) use service_signal::ServiceKind;
pub(crate) use service_signal::ServiceSignal;
