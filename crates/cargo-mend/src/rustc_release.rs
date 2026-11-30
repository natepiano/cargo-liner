//! Read the release that rustc reports in verbose version output.

use std::ffi::OsStr;
use std::process::Command;

pub(crate) const RUSTC_BIN: &str = "rustc";
pub(crate) const RUSTC_ENV: &str = "RUSTC";
const RELEASE_PREFIX: &str = "release: ";
const VERBOSE_VERSION: &str = "-vV";

pub(crate) fn read(rustc: &OsStr) -> Result<String, String> {
    let output = Command::new(rustc)
        .arg(VERBOSE_VERSION)
        .output()
        .map_err(|error| format!("cannot run {} {VERBOSE_VERSION}: {error}", rustc.display()))?;
    let rustc = rustc.display();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().map(str::trim).find(|line| !line.is_empty());
        let status = output.status;
        return Err(reason.map_or_else(
            || format!("{rustc} {VERBOSE_VERSION} failed ({status})"),
            |line| format!("{rustc} {VERBOSE_VERSION} failed ({status}): {line}"),
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse(&stdout)
        .map(str::to_owned)
        .ok_or_else(|| format!("{rustc} {VERBOSE_VERSION} did not report a valid release"))
}

fn parse(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(RELEASE_PREFIX))
        .map(str::trim)
        .filter(|release| {
            !release.is_empty()
                && release.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+')
                })
        })
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn reads_the_release_field() {
        assert_eq!(
            parse("rustc 1.99.1\r\nhost: aarch64-apple-darwin\r\nrelease: 1.99.1\r\n"),
            Some("1.99.1")
        );
        assert_eq!(parse("release: 1.100.0-nightly\n"), Some("1.100.0-nightly"));
    }

    #[test]
    fn rejects_missing_releases_and_path_components() {
        for stdout in ["rustc 1.99.1\n", "release: \n", "release: 1.99.1/other\n"] {
            assert_eq!(parse(stdout), None);
        }
    }
}
