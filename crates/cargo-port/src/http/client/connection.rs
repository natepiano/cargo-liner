use reqwest::Client;
use reqwest::Error;

use crate::config::HttpConfig;
use crate::constants::APP_NAME;

/// Whether this client discovers system proxies or connects directly.
#[derive(Clone, Copy)]
pub(super) enum ProxyPolicy {
    System,
    #[cfg(test)]
    Disabled,
}

pub(super) fn build_client(
    proxy_policy: ProxyPolicy,
    http_config: &HttpConfig,
) -> Result<Client, Error> {
    let builder = Client::builder()
        .timeout(http_config.timeout())
        .user_agent(APP_NAME);
    let builder = match proxy_policy {
        ProxyPolicy::System => builder,
        #[cfg(test)]
        ProxyPolicy::Disabled => builder.no_proxy(),
    };
    builder.build()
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
    use std::process::Command;
    use std::thread;

    use super::APP_NAME;
    use super::ProxyPolicy;
    use super::build_client;
    use crate::test_support;

    #[test]
    fn disabled_proxy_policy_ignores_proxy_environment() {
        const CHILD_MARKER: &str = "CARGO_PORT_PROXY_POLICY_CHILD";
        if std::env::var_os(CHILD_MARKER).is_some() {
            client_sends_app_user_agent_header();
            return;
        }
        // Only the `child: Command` receives these proxy settings; parallel tests keep their
        // environment.
        let mut child = Command::new(std::env::current_exe().expect("test executable"));
        child
            .args([
                "--exact",
                "http::client::connection::tests::disabled_proxy_policy_ignores_proxy_environment",
                "--nocapture",
            ])
            .env(CHILD_MARKER, "1");
        for key in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            child.env(key, "http://127.0.0.1:9");
        }
        for key in ["NO_PROXY", "no_proxy"] {
            child.env(key, "");
        }
        let output = child.output().expect("run isolated proxy fixture");
        assert!(
            output.status.success(),
            "direct request failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn client_sends_app_user_agent_header() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let addr = listener.local_addr().expect("read listener address");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut buffer = [0_u8; 4096];
            let size = stream.read(&mut buffer).expect("read request bytes");
            let request = String::from_utf8_lossy(&buffer[..size]).into_owned();
            let response = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK";
            stream.write_all(response).expect("write response");
            request
        });

        let runtime = test_support::test_runtime();
        let client = build_client(ProxyPolicy::Disabled, &crate::config::HttpConfig::default())
            .expect("build http client");
        let url = format!("http://{addr}/");
        let response = runtime
            .block_on(async { client.get(url).send().await })
            .expect("send request");
        assert!(response.status().is_success());

        let request = server.join().expect("join server thread");
        assert!(
            request.contains(&format!("user-agent: {APP_NAME}\r\n"))
                || request.contains(&format!("User-Agent: {APP_NAME}\r\n")),
            "expected request to include User-Agent header, got:\n{request}"
        );
    }
}
